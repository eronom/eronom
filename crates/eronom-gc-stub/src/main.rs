//! Minimal AOT runtime stub backed directly by `eronom-core` GC and MiMalloc.

mod loader;
mod platform;

#[global_allocator]
static GLOBAL: eronom_core::alloc::MiMalloc = eronom_core::alloc::MiMalloc;

fn main() {
    loader::run_stub_cli("eronom-gc-stub", None);
}
