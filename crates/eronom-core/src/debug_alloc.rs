use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};

static DEBUG_ALLOC_ENABLED: AtomicBool = AtomicBool::new(false);

struct DebugAllocTracker {
    live: HashMap<usize, usize>,
    freed_ranges: Vec<(usize, usize)>,
    total_allocs: usize,
    total_frees: usize,
    total_bytes: usize,
}

impl DebugAllocTracker {
    fn new() -> Self {
        Self {
            live: HashMap::new(),
            freed_ranges: Vec::new(),
            total_allocs: 0,
            total_frees: 0,
            total_bytes: 0,
        }
    }
}

fn tracker() -> &'static Mutex<DebugAllocTracker> {
    static TRACKER: OnceLock<Mutex<DebugAllocTracker>> = OnceLock::new();
    TRACKER.get_or_init(|| Mutex::new(DebugAllocTracker::new()))
}

pub fn init_from_env() {
    if let Ok(v) = std::env::var("ERONOM_DEBUG_ALLOC") {
        if v == "1" || v.eq_ignore_ascii_case("true") {
            set_enabled(true);
        }
    }
}

#[inline]
pub fn is_enabled() -> bool {
    DEBUG_ALLOC_ENABLED.load(Ordering::Relaxed)
}

#[inline]
pub fn enabled_flag_ptr() -> *const AtomicBool {
    &DEBUG_ALLOC_ENABLED as *const AtomicBool
}

pub fn set_enabled(enabled: bool) {
    DEBUG_ALLOC_ENABLED.store(enabled, Ordering::Release);
}

pub fn reset() {
    if let Ok(mut guard) = tracker().lock() {
        guard.live.clear();
        guard.freed_ranges.clear();
        guard.total_allocs = 0;
        guard.total_frees = 0;
        guard.total_bytes = 0;
    }
}

pub fn record_alloc(ptr: usize, size: usize) {
    if !is_enabled() || ptr == 0 {
        return;
    }
    if let Ok(mut guard) = tracker().lock() {
        let end = ptr.saturating_add(size.max(1));
        guard.freed_ranges.retain(|&(f_base, f_size)| {
            let f_end = f_base.saturating_add(f_size.max(1));
            end <= f_base || ptr >= f_end
        });
        guard.live.insert(ptr, size);
        guard.total_allocs += 1;
        guard.total_bytes += size;
    }
}

pub fn record_free(ptr: usize) -> Result<(), String> {
    if !is_enabled() || ptr == 0 {
        return Ok(());
    }
    let Ok(mut guard) = tracker().lock() else {
        return Ok(());
    };
    if let Some(sz) = guard.live.remove(&ptr) {
        if guard.freed_ranges.len() >= 4096 {
            guard.freed_ranges.drain(0..2048);
        }
        guard.freed_ranges.push((ptr, sz.max(1)));
        guard.total_frees += 1;
        return Ok(());
    }
    if guard.freed_ranges.iter().any(|&(base, _)| base == ptr) {
        return Err(format!(
            "DebugAllocator: double-free detected at pointer 0x{:x}",
            ptr
        ));
    }
    Err(format!(
        "DebugAllocator: invalid free of untracked pointer 0x{:x}",
        ptr
    ))
}

pub fn record_realloc(old_ptr: usize, new_ptr: usize, new_size: usize) -> Result<(), String> {
    if !is_enabled() {
        return Ok(());
    }
    if old_ptr != 0 {
        record_free(old_ptr)?;
    }
    if new_ptr != 0 {
        record_alloc(new_ptr, new_size);
    }
    Ok(())
}

pub fn check_access(ptr: usize) -> Result<(), String> {
    if !is_enabled() || ptr == 0 {
        return Ok(());
    }
    let Ok(guard) = tracker().lock() else {
        return Ok(());
    };
    for &(base, size) in &guard.freed_ranges {
        let end = base.saturating_add(size.max(1));
        if ptr >= base && ptr < end {
            return Err(format!(
                "DebugAllocator: use-after-free access at pointer 0x{:x} (freed block 0x{:x}..0x{:x})",
                ptr, base, end
            ));
        }
    }
    Ok(())
}

pub fn live_count() -> usize {
    tracker().lock().map(|g| g.live.len()).unwrap_or(0)
}

pub fn live_bytes() -> usize {
    tracker().lock().map(|g| g.live.values().sum()).unwrap_or(0)
}

pub fn report_leaks() -> Vec<(usize, usize)> {
    tracker()
        .lock()
        .map(|g| {
            let mut items: Vec<(usize, usize)> = g.live.iter().map(|(&p, &s)| (p, s)).collect();
            items.sort_by_key(|(p, _)| *p);
            items
        })
        .unwrap_or_default()
}

pub fn format_leak_report() -> Option<String> {
    let leaks = report_leaks();
    if leaks.is_empty() {
        return None;
    }
    let total_bytes: usize = leaks.iter().map(|(_, s)| *s).sum();
    let mut out = format!(
        "DebugAllocator: detected {} leaked allocation(s) totaling {} byte(s):\n",
        leaks.len(),
        total_bytes
    );
    for (ptr, size) in leaks.iter().take(16) {
        out.push_str(&format!("  - 0x{:x} ({} bytes)\n", ptr, size));
    }
    if leaks.len() > 16 {
        out.push_str(&format!("  ... and {} more\n", leaks.len() - 16));
    }
    Some(out)
}
