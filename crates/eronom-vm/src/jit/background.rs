//! Off-thread background JIT compilation worker using owned immutable snapshots.
//!
//! Only plain copied bytecode metadata and opaque integer immediates cross the
//! thread boundary; live VM, GC, and shape pointers are never dereferenced off-thread.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::ffi::c_void;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{mpsc, OnceLock};

use crate::vm::bytecode::{ExceptionHandler, Function, Instruction, OpCode, RawOpMeta};
use crate::vm::gc::{GcData, GcObject};

use super::clif::CraneliftJitEngine;
use super::feedback::{alloc_call_ic_slot, alloc_global_ic_cell, alloc_prop_ic_slot};

static JIT_EPOCH: AtomicU64 = AtomicU64::new(1);

#[inline]
pub fn current_jit_epoch() -> u64 {
    JIT_EPOCH.load(Ordering::Acquire)
}

pub fn bump_jit_epoch() -> u64 {
    JIT_EPOCH.fetch_add(1, Ordering::AcqRel) + 1
}

#[derive(Clone)]
pub struct CompileSnapshot {
    pub code: Vec<Instruction>,
    pub constants_bits: Vec<u64>,
    pub raw_ops: Vec<RawOpMeta>,
    pub handlers: Vec<ExceptionHandler>,
    pub arity: usize,
    pub is_async: bool,
    pub has_loop: bool,
    pub is_pure: bool,
    pub self_func_obj_addr: Option<usize>,
    pub self_fn_get_pcs: HashSet<usize>,
    pub prop_ic_addrs: HashMap<usize, usize>,
    pub call_ic_addrs: HashMap<usize, usize>,
    pub global_ic_addrs: HashMap<usize, usize>,
    pub epoch: u64,
}

impl CompileSnapshot {
    /// Captures an immutable `Send` snapshot on the VM thread.
    /// All inline-cache slots are pre-allocated in the caller thread's feedback arena.
    pub fn from_live(func: &Function, func_obj: Option<*mut GcObject>) -> Self {
        let mut self_fn_get_pcs = HashSet::new();
        let mut prop_ic_addrs = HashMap::new();
        let mut call_ic_addrs = HashMap::new();
        let mut global_ic_addrs = HashMap::new();

        for (pc, inst) in func.chunk.code.iter().enumerate() {
            match inst.op {
                OpCode::GetGlobal => {
                    let is_self_fn_get = func_obj.is_some()
                        && func.name.as_deref().is_some_and(|fn_name| {
                            func.chunk
                                .constants
                                .get(inst.operand as usize)
                                .and_then(|v| v.as_str())
                                == Some(fn_name)
                        });
                    if is_self_fn_get {
                        self_fn_get_pcs.insert(pc);
                    } else {
                        global_ic_addrs.insert(pc, alloc_global_ic_cell() as usize);
                    }
                }
                OpCode::GetProperty | OpCode::SetProperty => {
                    prop_ic_addrs.insert(pc, alloc_prop_ic_slot() as usize);
                }
                OpCode::Call => {
                    call_ic_addrs.insert(pc, alloc_call_ic_slot() as usize);
                }
                _ => {}
            }
        }

        Self {
            code: func.chunk.code.clone(),
            constants_bits: func.chunk.constants.iter().map(|v| v.0).collect(),
            raw_ops: func.chunk.raw_ops.clone(),
            handlers: func.chunk.handlers.clone(),
            arity: func.arity,
            is_async: func.is_async,
            has_loop: func.has_loop,
            is_pure: func.is_pure,
            self_func_obj_addr: func_obj.map(|p| p as usize),
            self_fn_get_pcs,
            prop_ic_addrs,
            call_ic_addrs,
            global_ic_addrs,
            epoch: current_jit_epoch(),
        }
    }

    #[inline]
    pub fn find_handler(&self, ip: usize) -> Option<&ExceptionHandler> {
        self.handlers
            .iter()
            .filter(|h| ip >= h.try_start && ip < h.try_end)
            .min_by_key(|h| h.try_end - h.try_start)
    }
}

struct CompileJob {
    snapshot: CompileSnapshot,
    reply: mpsc::Sender<CompileOutput>,
}

struct CompileOutput {
    code_ptr: Option<usize>,
    epoch: u64,
}

fn worker_sender() -> Option<&'static mpsc::SyncSender<CompileJob>> {
    static WORKER: OnceLock<Option<mpsc::SyncSender<CompileJob>>> = OnceLock::new();
    WORKER
        .get_or_init(|| {
            let (tx, rx) = mpsc::sync_channel::<CompileJob>(8);
            std::thread::Builder::new()
                .name("eronom-jit-worker".into())
                .spawn(move || {
                    let mut engine = match CraneliftJitEngine::new() {
                        Ok(e) => e,
                        Err(_) => return,
                    };
                    for job in rx {
                        if job.snapshot.epoch != current_jit_epoch() {
                            let _ = job.reply.send(CompileOutput {
                                code_ptr: None,
                                epoch: job.snapshot.epoch,
                            });
                            continue;
                        }
                        let compiled = engine
                            .compile_snapshot(&job.snapshot)
                            .ok()
                            .map(|p| p as usize);
                        let _ = job.reply.send(CompileOutput {
                            code_ptr: compiled,
                            epoch: job.snapshot.epoch,
                        });
                    }
                })
                .ok()?;
            Some(tx)
        })
        .as_ref()
}

struct PendingCompile {
    reply: mpsc::Receiver<CompileOutput>,
    epoch: u64,
}

thread_local! {
    static PENDING_COMPILES: RefCell<HashMap<usize, PendingCompile>> = RefCell::new(HashMap::new());
}

pub fn clear_pending_compiles() {
    PENDING_COMPILES.with(|map| map.borrow_mut().clear());
}

pub fn sync_jit_forced() -> bool {
    static FORCED: OnceLock<bool> = OnceLock::new();
    *FORCED.get_or_init(|| {
        std::env::var("ER_SYNC_JIT").is_ok_and(|v| v != "0" && !v.eq_ignore_ascii_case("false"))
    })
}

/// Polls an in-flight background compilation for `func_obj` or enqueues a new snapshot.
/// Returns `Some(ptr)` once compiled code is ready and its epoch still matches.
pub fn poll_or_enqueue(func_obj: *mut GcObject) -> Option<*const c_void> {
    let func = match unsafe { &(*func_obj).data } {
        GcData::Function(f) => f,
        _ => return None,
    };
    if let Some(ptr) = func.jit_ptr.get() {
        return Some(ptr);
    }

    let key = func_obj as usize;
    let cur_epoch = current_jit_epoch();

    enum PollState {
        NotStarted,
        StillRunning,
        Finished(Option<*const c_void>),
        StaleOrDisconnected,
    }

    let state = PENDING_COMPILES.with(|cell| {
        let mut map = cell.borrow_mut();
        let Some(pending) = map.get(&key) else {
            return PollState::NotStarted;
        };
        if pending.epoch != cur_epoch {
            map.remove(&key);
            return PollState::StaleOrDisconnected;
        }
        match pending.reply.try_recv() {
            Ok(out) => {
                map.remove(&key);
                if out.epoch == cur_epoch {
                    PollState::Finished(out.code_ptr.map(|p| p as *const c_void))
                } else {
                    PollState::StaleOrDisconnected
                }
            }
            Err(mpsc::TryRecvError::Empty) => PollState::StillRunning,
            Err(mpsc::TryRecvError::Disconnected) => {
                map.remove(&key);
                PollState::StaleOrDisconnected
            }
        }
    });

    match state {
        PollState::Finished(Some(ptr)) => {
            func.jit_ptr.set(Some(ptr));
            return Some(ptr);
        }
        PollState::StillRunning | PollState::Finished(None) => return None,
        PollState::NotStarted | PollState::StaleOrDisconnected => {}
    }

    let Some(tx) = worker_sender() else {
        return None;
    };
    let snapshot = CompileSnapshot::from_live(func, Some(func_obj));
    let epoch = snapshot.epoch;
    let (reply_tx, reply_rx) = mpsc::channel();
    let job = CompileJob {
        snapshot,
        reply: reply_tx,
    };
    match tx.try_send(job) {
        Ok(()) => {
            PENDING_COMPILES.with(|cell| {
                cell.borrow_mut().insert(
                    key,
                    PendingCompile {
                        reply: reply_rx,
                        epoch,
                    },
                );
            });
            None
        }
        Err(_) => None,
    }
}
