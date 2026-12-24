use crate::vm::execute::types::VM;
use crate::vm::value::Value;
use crate::vm::gc::{gc_free_all, GcData};
use crate::frontend::parse_and_resolve_imports;
use crate::vm::compiler::Compiler;

fn run_jit_script(source: &str) -> Result<VM, String> {
    let temp_dir = std::env::current_dir().unwrap().join("target").join(format!("test_jit_spec_{}", std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
    std::fs::create_dir_all(&temp_dir).unwrap();
    let main_path = temp_dir.join("main.er");
    std::fs::write(&main_path, source).unwrap();

    let stmts = parse_and_resolve_imports(&main_path)?;
    let compiler = Compiler::new();
    let function = compiler.compile(&stmts)?;

    let mut vm = VM::new();
    vm.use_jit = true;
    vm.jit_threshold = 0;
    crate::vm::execute::fiber::register_fiber_natives(&mut vm);
    vm.register_global("print", Value::native_function(|_| Value::null()));
    vm.register_global("sleep", Value::native_function(crate::vm::er_http::native_sleep));

    let func_ptr = crate::vm::gc::gc_allocate(GcData::Function(Box::new(function)));
    vm.run_function_ptr(func_ptr)?;
    let _ = std::fs::remove_dir_all(&temp_dir);
    Ok(vm)
}

#[test]
fn test_pure_function_annotated_in_bytecode() {
    let _lock = crate::vm::gc::TEST_GC_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    gc_free_all();
    let temp_file = std::env::temp_dir().join(format!("test_pure_{}.er", std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
    std::fs::write(&temp_file, r#"
        const fib = fn(n) {
            if (n <= 1) {
                return n
            }
            return fib(n - 1) + fib(n - 2)
        }
    "#).unwrap();
    let stmts = parse_and_resolve_imports(&temp_file).unwrap();
    let compiler = Compiler::new();
    let function = compiler.compile(&stmts).unwrap();
    let _ = std::fs::remove_file(&temp_file);

    // Find the fib function constant
    let fib_fn = function.chunk.constants.iter().find_map(|val| {
        if val.is_function() {
            let ptr = val.as_gc_ptr();
            match unsafe { &(*ptr).data } {
                GcData::Function(f) => Some(f.clone()),
                _ => None,
            }
        } else {
            None
        }
    }).expect("fib function constant not found");

    assert!(fib_fn.is_pure, "fib should be marked is_pure = true");
    assert!(!fib_fn.can_suspend, "fib should be marked can_suspend = false");
}

#[test]
fn test_impure_function_annotated_in_bytecode() {
    let _lock = crate::vm::gc::TEST_GC_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    gc_free_all();
    let temp_file = std::env::temp_dir().join(format!("test_impure_{}.er", std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
    std::fs::write(&temp_file, r#"
        const log_and_add = fn(x) {
            print(x)
            return x + 1
        }
    "#).unwrap();
    let stmts = parse_and_resolve_imports(&temp_file).unwrap();
    let compiler = Compiler::new();
    let function = compiler.compile(&stmts).unwrap();
    let _ = std::fs::remove_file(&temp_file);

    let fn_obj = function.chunk.constants.iter().find_map(|val| {
        if val.is_function() {
            let ptr = val.as_gc_ptr();
            match unsafe { &(*ptr).data } {
                GcData::Function(f) => Some(f.clone()),
                _ => None,
            }
        } else {
            None
        }
    }).expect("log_and_add function constant not found");

    assert!(!fn_obj.is_pure, "log_and_add should be marked is_pure = false");
    assert!(!fn_obj.can_suspend, "log_and_add should be marked can_suspend = false");
}

#[test]
fn test_suspending_function_annotated_in_bytecode() {
    let _lock = crate::vm::gc::TEST_GC_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    gc_free_all();
    let temp_file = std::env::temp_dir().join(format!("test_suspend_{}.er", std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
    std::fs::write(&temp_file, r#"
        const do_sleep = fn() {
            sleep(10)
            return 1
        }
    "#).unwrap();
    let stmts = parse_and_resolve_imports(&temp_file).unwrap();
    let compiler = Compiler::new();
    let function = compiler.compile(&stmts).unwrap();
    let _ = std::fs::remove_file(&temp_file);

    let fn_obj = function.chunk.constants.iter().find_map(|val| {
        if val.is_function() {
            let ptr = val.as_gc_ptr();
            match unsafe { &(*ptr).data } {
                GcData::Function(f) => Some(f.clone()),
                _ => None,
            }
        } else {
            None
        }
    }).expect("do_sleep function constant not found");

    assert!(!fn_obj.is_pure, "do_sleep should be marked is_pure = false");
    assert!(fn_obj.can_suspend, "do_sleep should be marked can_suspend = true");
}

#[test]
fn test_jit_execution_pure_fibonacci() {
    let _lock = crate::vm::gc::TEST_GC_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    gc_free_all();
    let src = r#"
        const fib = fn(n) {
            if (n <= 1) {
                return n
            }
            return fib(n - 1) + fib(n - 2)
        }
        let res = fib(20)
    "#;
    let vm = run_jit_script(src).unwrap();
    assert_eq!(vm.get_global("res").unwrap().as_number(), 6765.0);
}

#[test]
fn test_jit_execution_pure_tight_loop() {
    let _lock = crate::vm::gc::TEST_GC_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    gc_free_all();
    let src = r#"
        let sum = 0
        for i in 1..10001 {
            sum = sum + i
        }
    "#;
    let vm = run_jit_script(src).unwrap();
    assert_eq!(vm.get_global("sum").unwrap().as_number(), 50005000.0);
}

#[test]
fn test_jit_execution_sync_attribute_purity() {
    let _lock = crate::vm::gc::TEST_GC_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    gc_free_all();
    let temp_file = std::env::temp_dir().join(format!("test_sync_attr_{}.er", std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
    std::fs::write(&temp_file, r#"
        @sync
        fn compute(a, b) {
            return (a * b) + 42
        }
    "#).unwrap();
    let stmts = parse_and_resolve_imports(&temp_file).unwrap();
    let compiler = Compiler::new();
    let function = compiler.compile(&stmts).unwrap();
    let _ = std::fs::remove_file(&temp_file);

    let fn_obj = function.chunk.constants.iter().find_map(|val| {
        if val.is_function() {
            let ptr = val.as_gc_ptr();
            match unsafe { &(*ptr).data } {
                GcData::Function(f) => Some(f.clone()),
                _ => None,
            }
        } else {
            None
        }
    }).expect("compute function constant not found");

    assert!(fn_obj.is_pure, "@sync compute should be is_pure = true");
    assert!(!fn_obj.can_suspend, "@sync compute should be can_suspend = false");
}

fn run_vm_script_mode(source: &str, use_jit: bool) -> Result<VM, String> {
    let temp_dir = std::env::current_dir().unwrap().join("target").join(format!(
        "test_jit_mode_{}_{}",
        use_jit,
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
    ));
    std::fs::create_dir_all(&temp_dir).unwrap();
    let main_path = temp_dir.join("main.er");
    std::fs::write(&main_path, source).unwrap();

    let stmts = parse_and_resolve_imports(&main_path)?;
    let compiler = Compiler::new();
    let function = compiler.compile(&stmts)?;

    let mut vm = VM::new();
    vm.use_jit = use_jit;
    vm.jit_threshold = 0;
    crate::vm::execute::fiber::register_fiber_natives(&mut vm);
    vm.register_global("print", Value::native_function(|_| Value::null()));
    vm.register_global("sleep", Value::native_function(crate::vm::er_http::native_sleep));

    let func_ptr = crate::vm::gc::gc_allocate(GcData::Function(Box::new(function)));
    vm.run_function_ptr(func_ptr)?;
    let _ = std::fs::remove_dir_all(&temp_dir);
    Ok(vm)
}

#[test]
fn test_jit_mod_and_bitwise_parity() {
    let _lock = crate::vm::gc::TEST_GC_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    gc_free_all();
    let src = r#"
        fn compute() {
            let acc = 0
            for i in 1..200 {
                acc = acc + (i % 7)
            }
            let neg_mod = -17 % 5
            let float_mod = 7.5 % 2.0
            let b_and = 255 & 15
            let b_or = 16 | 3
            let b_xor = 255 ^ 15
            let b_not = ~0
            let shl = 3 << 4
            let shr = -32 >> 2
            let big_shl = 1 << 65
            return acc + neg_mod + float_mod + b_and + b_or + b_xor + b_not + shl + shr + big_shl
        }
        let out = compute()
    "#;
    let vm_interp = run_vm_script_mode(src, false).unwrap();
    gc_free_all();
    let vm_jit = run_vm_script_mode(src, true).unwrap();
    assert_eq!(
        vm_jit.get_global("out").unwrap().as_number(),
        vm_interp.get_global("out").unwrap().as_number()
    );
}

#[test]
fn test_jit_loop_gc_safepoint_resumes_accurately() {
    let _lock = crate::vm::gc::TEST_GC_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    gc_free_all();
    crate::vm::gc::GC_NEEDS_STEP.store(true, std::sync::atomic::Ordering::Release);
    let src = r#"
        fn sum_loop(n) {
            let s = 0
            for i in 1..n {
                s = s + i
            }
            return s
        }
        let total = sum_loop(501)
    "#;
    let vm = run_vm_script_mode(src, true).unwrap();
    assert_eq!(vm.get_global("total").unwrap().as_number(), 125250.0);
    assert!(!crate::vm::gc::GC_NEEDS_STEP.load(std::sync::atomic::Ordering::Acquire));
}

#[test]
fn test_jit_try_catch_parity() {
    let _lock = crate::vm::gc::TEST_GC_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    gc_free_all();
    let src = r#"
        fn boom(x) {
            if (x == 1) {
                throw "direct"
            }
            if (x == 2) {
                throw "helper_err"
            }
            return 42
        }
        fn exercise() {
            let res = 0
            try {
                let before = 10
                boom(1)
                res = before
            } catch (e) {
                if (e == "direct") {
                    res = res + 100
                }
            }
            try {
                let r = boom(2)
                res = res + r
            } catch (e2) {
                res = res + 200
            }
            try {
                try {
                    throw "nested"
                } catch (inner) {
                    if (inner == "nested") {
                        res = res + 30
                    }
                    throw "outer"
                }
            } catch (outer) {
                if (outer == "outer") {
                    res = res + 4
                }
            }
            res = res + boom(0)
            return res
        }
        let final_val = exercise()
    "#;
    let vm_interp = run_vm_script_mode(src, false).unwrap();
    gc_free_all();
    let vm_jit = run_vm_script_mode(src, true).unwrap();
    assert_eq!(
        vm_jit.get_global("final_val").unwrap().as_number(),
        vm_interp.get_global("final_val").unwrap().as_number()
    );
    assert_eq!(vm_jit.get_global("final_val").unwrap().as_number(), 376.0);
}

#[test]
fn test_jit_polymorphic_and_heap_struct_ic_parity() {
    let _lock = crate::vm::gc::TEST_GC_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    gc_free_all();
    let src = r#"
        fn read_x(o) {
            return o.kx
        }
        fn write_x(o, v) {
            o.kx = v
        }
        fn run_ic() {
            let s1 = { kx: 1 }
            let s2 = { a: 0, kx: 2 }
            let s3 = { a: 0, b: 0, kx: 3 }
            let s4 = { a: 0, b: 0, c: 0, kx: 4 }
            let s5 = { a: 0, b: 0, c: 0, d: 0, kx: 5 }
            let s6 = { a: 0, b: 0, c: 0, d: 0, e: 0, kx: 6 }
            let sum = 0
            for i in 0..50 {
                sum = sum + read_x(s1) + read_x(s2) + read_x(s3) + read_x(s4) + read_x(s5) + read_x(s6)
                write_x(s1, i)
                write_x(s5, i + 10)
            }
            sum = sum + s1.kx + s5.kx
            return sum
        }
        let total = run_ic()
    "#;
    let vm_interp = run_vm_script_mode(src, false).unwrap();
    gc_free_all();
    let vm_jit = run_vm_script_mode(src, true).unwrap();
    assert_eq!(
        vm_jit.get_global("total").unwrap().as_number(),
        vm_interp.get_global("total").unwrap().as_number()
    );
}

#[test]
fn test_jit_inline_array_index_and_write_barrier_parity() {
    let _lock = crate::vm::gc::TEST_GC_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    gc_free_all();
    let src = r#"
        fn run_arr() {
            let arr = []
            for i in 0..64 {
                arr[i] = { val: i }
            }
            let sum = 0
            for i in 0..64 {
                sum = sum + arr[i].val
            }
            let oob = arr[999]
            if (oob == null) {
                sum = sum + 1
            }
            return sum
        }
        let out = run_arr()
    "#;
    let vm_interp = run_vm_script_mode(src, false).unwrap();
    gc_free_all();
    let vm_jit = run_vm_script_mode(src, true).unwrap();
    assert_eq!(
        vm_jit.get_global("out").unwrap().as_number(),
        vm_interp.get_global("out").unwrap().as_number()
    );
    assert_eq!(vm_jit.get_global("out").unwrap().as_number(), 2017.0);
}

#[test]
fn test_jit_call_ic_monomorphic_polymorphic_and_closure_parity() {
    let _lock = crate::vm::gc::TEST_GC_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    gc_free_all();
    let src = r#"
        fn add1(x) { return x + 1 }
        fn add2(x) { return x + 2 }
        fn mul2(x) { return x * 2 }
        fn sub1(x) { return x - 1 }
        fn neg(x)  { return -x }
        fn make_acc(base) {
            let total = base
            return fn(delta) {
                total = total + delta
                return total
            }
        }
        fn invoke(f, x) {
            return f(x)
        }
        fn run_calls() {
            let fns = [add1, add2, mul2, sub1, neg]
            let s = 0
            for i in 0..200 {
                s = s + add1(i)
                s = s + invoke(fns[i % 5], i)
            }
            let acc = make_acc(10)
            s = s + acc(5) + acc(7)
            return s
        }
        let res = run_calls()
    "#;
    let vm_interp = run_vm_script_mode(src, false).unwrap();
    gc_free_all();
    let vm_jit = run_vm_script_mode(src, true).unwrap();
    assert_eq!(
        vm_jit.get_global("res").unwrap().as_number(),
        vm_interp.get_global("res").unwrap().as_number()
    );
}

#[test]
fn test_jit_global_ic_invalidation_and_multi_vm_parity() {
    let _lock = crate::vm::gc::TEST_GC_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    gc_free_all();
    let src = r#"
        let g = 10
        fn read_g() {
            return g
        }
        fn run_globals() {
            let s = 0
            for i in 0..50 {
                s = s + read_g()
                if (i == 20) {
                    g = 25
                }
            }
            return s
        }
        let total = run_globals()
    "#;
    let vm_interp = run_vm_script_mode(src, false).unwrap();
    gc_free_all();
    let vm_jit = run_vm_script_mode(src, true).unwrap();
    assert_eq!(
        vm_jit.get_global("total").unwrap().as_number(),
        vm_interp.get_global("total").unwrap().as_number()
    );
    assert_eq!(vm_jit.get_global("total").unwrap().as_number(), 935.0);
}

#[test]
fn test_jit_unboxed_loop_and_deopt_parity() {
    let _lock = crate::vm::gc::TEST_GC_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    gc_free_all();
    let src = r#"
        fn mod_sum(n) {
            let sum = 0
            for i in 1..n {
                sum = sum + (i % 7)
            }
            return sum
        }
        fn bit_loop(n) {
            let acc = 0
            for i in 0..n {
                acc = acc + ((i & 15) ^ 3)
            }
            return acc
        }
        fn overflow_deopt(start) {
            let x = start
            for i in 0..10 {
                x = x + 1
            }
            return x
        }
        fn float_entry_fallback(start) {
            let x = start
            for i in 0..10 {
                x = x + 1
            }
            return x
        }
        fn neg_mod_deopt(a) {
            let x = a
            let s = 0
            for i in 0..5 {
                s = s + (x % 3)
                x = x - 1
            }
            return s
        }
        let r_mod = mod_sum(1000)
        let r_bit = bit_loop(500)
        let r_ovf = overflow_deopt(9007199254740988)
        let r_flt = float_entry_fallback(1.5)
        let r_neg = neg_mod_deopt(1)
    "#;
    let vm_interp = run_vm_script_mode(src, false).unwrap();
    gc_free_all();
    let vm_jit = run_vm_script_mode(src, true).unwrap();
    for name in ["r_mod", "r_bit", "r_ovf", "r_flt", "r_neg"] {
        assert_eq!(
            vm_jit.get_global(name).unwrap().as_number(),
            vm_interp.get_global(name).unwrap().as_number(),
            "mismatch for {name}"
        );
    }
}

#[test]
fn test_jit_background_worker_compiles_and_resets_cleanly() {
    let _lock = crate::vm::gc::TEST_GC_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    gc_free_all();
    crate::jit::reset_jit_state();

    let temp_dir = std::env::current_dir().unwrap().join("target").join(format!(
        "test_jit_bg_{}",
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
    ));
    std::fs::create_dir_all(&temp_dir).unwrap();
    let main_path = temp_dir.join("main.er");
    std::fs::write(
        &main_path,
        r#"
            fn hot_add(a, b) {
                return a * 3 + b
            }
            let acc = 0
            for i in 0..40 {
                acc = acc + hot_add(i, 5)
            }
        "#,
    )
    .unwrap();
    let stmts = parse_and_resolve_imports(&main_path).unwrap();
    let function = Compiler::new().compile(&stmts).unwrap();
    let mut vm = VM::new();
    vm.use_jit = true;
    vm.jit_threshold = 5;
    let func_ptr = crate::vm::gc::gc_allocate(GcData::Function(Box::new(function)));
    let hot_fn_obj = unsafe {
        match &(*func_ptr).data {
            GcData::Function(f) => f
                .chunk
                .constants
                .iter()
                .find(|v| v.is_function())
                .map(|v| v.as_gc_ptr())
                .expect("hot_add constant"),
            _ => unreachable!(),
        }
    };
    vm.run_function_ptr(func_ptr).unwrap();
    assert_eq!(vm.get_global("acc").unwrap().as_number(), 2540.0);

    // Give the background worker time to complete and confirm polling installs jit_ptr.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    let mut installed = false;
    while std::time::Instant::now() < deadline {
        if crate::jit::background::poll_or_enqueue(hot_fn_obj).is_some() {
            installed = true;
            break;
        }
        std::thread::yield_now();
    }
    assert!(installed, "expected background worker to publish jit_ptr");

    // Also enqueue a brand-new uncompiled function directly to prove the worker thread builds it.
    let fresh_fn_path = temp_dir.join("fresh.er");
    std::fs::write(&fresh_fn_path, "fn worker_only(x) { return x * 7 + 1 }").unwrap();
    let fresh_stmts = parse_and_resolve_imports(&fresh_fn_path).unwrap();
    let fresh_root = Compiler::new().compile(&fresh_stmts).unwrap();
    let fresh_fn_obj = fresh_root
        .chunk
        .constants
        .iter()
        .find(|v| v.is_function())
        .map(|v| v.as_gc_ptr())
        .expect("worker_only constant");
    let first_poll = crate::jit::background::poll_or_enqueue(fresh_fn_obj);
    assert!(first_poll.is_none(), "expected initial enqueue to return None");
    let mut worker_ready = false;
    let deadline2 = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while std::time::Instant::now() < deadline2 {
        if crate::jit::background::poll_or_enqueue(fresh_fn_obj).is_some() {
            worker_ready = true;
            break;
        }
        std::thread::yield_now();
    }
    assert!(worker_ready, "expected background worker to compile fresh function");

    // Epoch bump clears pending jobs safely without crashing.
    let epoch_before = crate::jit::background::current_jit_epoch();
    crate::jit::reset_jit_state();
    assert!(crate::jit::background::current_jit_epoch() > epoch_before);
    let _ = std::fs::remove_dir_all(&temp_dir);
}

#[test]
fn test_jit_raw_mem_debug_alloc_guard_parity() {
    let _lock = crate::vm::gc::TEST_GC_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    gc_free_all();
    let prev = eronom_core::debug_alloc::is_enabled();
    let src = r#"
        fn sum_raw() {
            let mut s = 0
            raw {
                let p: *i32 = Memory.alloc<i32>(8)
                for i in 0..8 {
                    p[i] = i * 10
                }
                for i in 0..8 {
                    s = s + p[i]
                }
                Memory.free(p)
            }
            return s
        }
        let out = sum_raw()
    "#;
    eronom_core::debug_alloc::set_enabled(false);
    let vm_fast = run_vm_script_mode(src, true).unwrap();
    assert_eq!(vm_fast.get_global("out").unwrap().as_number(), 280.0);

    eronom_core::debug_alloc::set_enabled(true);
    let vm_dbg = run_vm_script_mode(src, true).unwrap();
    assert_eq!(vm_dbg.get_global("out").unwrap().as_number(), 280.0);

    let uaf_src = r#"
        raw {
            let p: *i32 = Memory.alloc<i32>(4)
            Memory.free(p)
            let bad: i32 = p[0]
        }
    "#;
    let uaf_res = run_vm_script_mode(uaf_src, true);
    assert!(uaf_res.is_err(), "expected debug allocator UAF check to fire in JIT");
    eronom_core::debug_alloc::set_enabled(prev);
}

#[test]
fn test_jit_call_ic_nested_frame_reallocation_regression() {
    let _lock = crate::vm::gc::TEST_GC_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let src = r#"
        fn wrap_chunk(id, body) {
            let cid = ""
            if (id != null) { cid = "" + id }
            let inner = ""
            if (body != null) { inner = "" + body }
            return "[" + cid + ":" + inner + "]"
        }
        fn render_hole(x) {
            let out = ""
            let items = ["a", "b"]
            for item in items {
                out = out + item + x
            }
            return out
        }
        fn dispatch(x) {
            let a = wrap_chunk("0", render_hole(x))
            let b = wrap_chunk("1", render_hole(x))
            return a + "|" + b
        }
        let mut last = ""
        for i in 0..32 {
            let x = "" + i
            last = dispatch(x)
        }
    "#;

    let mut last_len = 0usize;
    for sync_mode in [false, true] {
        gc_free_all();
        crate::jit::reset_jit_state();
        if sync_mode {
            unsafe { std::env::set_var("ER_SYNC_JIT", "1"); }
        } else {
            unsafe { std::env::remove_var("ER_SYNC_JIT"); }
        }
        let vm = run_vm_script_mode(src, true).unwrap();
        let got = vm.get_global("last").unwrap().as_str().unwrap().to_string();
        assert_eq!(got, "[0:a31b31]|[1:a31b31]");
        last_len = got.len();
    }
    unsafe { std::env::remove_var("ER_SYNC_JIT"); }
    assert_eq!(last_len, 21);
}
