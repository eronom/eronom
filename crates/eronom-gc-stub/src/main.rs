//! Minimal AOT runtime stub backed directly by `eronom-core` GC and MiMalloc.

mod loader;
mod platform;

use eronom_core::aot_payload::AotNativePayload;

#[global_allocator]
static GLOBAL: eronom_core::alloc::MiMalloc = eronom_core::alloc::MiMalloc;

fn main() {
    // 1. Direct payload file execution flag used by toolchain verification tests
    let args: Vec<String> = std::env::args().collect();
    if args.len() == 3 && args[1] == "--run-payload" {
        match std::fs::read(&args[2])
            .map_err(|e| format!("Failed to read AOT payload '{}': {}", args[2], e))
            .and_then(|bytes| AotNativePayload::decode(&bytes))
            .and_then(|payload| loader::execute_payload(&payload, None))
        {
            Ok(code) => std::process::exit(code as i32),
            Err(err) => {
                eprintln!("AOT payload execution error: {}", err);
                std::process::exit(1);
            }
        }
    }

    // 2. Self-contained executable mode: extract `ERONOM_AOT_v1` payload appended to current exe
    let exe_path = match std::env::current_exe() {
        Ok(p) => p,
        Err(e) => {
            eprintln!("Failed to locate executable: {}", e);
            std::process::exit(1);
        }
    };

    let exe_bytes = match std::fs::read(&exe_path) {
        Ok(b) => b,
        Err(e) => {
            eprintln!("Failed to read executable bytes: {}", e);
            std::process::exit(1);
        }
    };

    match AotNativePayload::extract_from_executable_bytes(&exe_bytes) {
        Ok(Some(payload)) => match loader::execute_payload(&payload, None) {
            Ok(code) => std::process::exit(code as i32),
            Err(err) => {
                eprintln!("Runtime execution error: {}", err);
                std::process::exit(1);
            }
        },
        Ok(None) => {
            eprintln!("eronom-gc-stub: no embedded Eronom AOT payload found.");
            std::process::exit(1);
        }
        Err(err) => {
            eprintln!("Corrupted Eronom AOT payload: {}", err);
            std::process::exit(1);
        }
    }
}
