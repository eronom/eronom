use std::process::Command;

use eronom::frontend::{check_program, lex, parse_and_resolve_imports, Parser};
use eronom::jit;
use eronom::vm::{gc_free_all, Compiler, VM};

struct DebugAllocTestGuard;

impl Drop for DebugAllocTestGuard {
    fn drop(&mut self) {
        eronom_core::debug_alloc::set_enabled(false);
        eronom_core::debug_alloc::reset();
        jit::reset_jit_state();
        gc_free_all();
    }
}

#[test]
fn test_manual_memory_full_e2e_suite_vm_and_jit() {
    let source = r#"
        struct Stats {
            packets_processed: int,
        }

        struct Person {
            name: str,
            age: i32,
        }

        struct RawTransform {
            x: i32,
            y: i32,
        }

        struct RawPlayer embed RawTransform {
            hp: i32,
        }

        fn processNetworkPacket(buffer_size: int): Stats {
            let mut stats: Stats = Stats { packets_processed: 0 };

            raw {
                let ptr: *i32 = Memory.alloc(buffer_size);
                defer Memory.free(ptr);

                ptr[0] = 0x12345678;
                ptr[1] = 100;

                let magic: i32 = ptr[0];
                if (magic == 0x12345678) {
                    stats.packets_processed += 1;
                }
            }

            return stats;
        }

        fn allocOwnedPacket(should_fail: bool): ?*i32 {
            raw {
                let buf: *i32 = Memory.alloc<i32>(4);
                errdefer Memory.free(buf);

                buf[0] = 77;
                if (should_fail) {
                    throw "packet corrupted";
                }
                return buf;
            }
        }

        let mut out_packets = 0;
        let mut out_p0_name = "";
        let mut out_p0_age = 0;
        let mut out_p1_name = "";
        let mut out_p1_age = 0;
        let mut out_stack_name = "";
        let mut out_stack_age = 0;
        let mut out_greeting = "";
        let mut out_arena_total = 0;
        let mut out_embed_sum = 0;
        let mut out_errdefer_caught = false;
        let mut out_owned_val = 0;
        let mut out_fb_sum = 0;
        let mut out_vec_len = 0;
        let mut out_leaks = 999;

        raw {
            DebugAllocator.reset();

            let pkt_stats = processNetworkPacket(256);
            out_packets = pkt_stats.packets_processed;

            let people: *Person = Memory.alloc(2 * sizeof(Person));
            defer Memory.free(people);

            people.name = "vishnu";
            people.age = 25;
            people[1].name = "arjun";
            people[1].age = 30;

            out_p0_name = people.name;
            out_p0_age = people.age;
            out_p1_name = people[1].name;
            out_p1_age = people[1].age;

            let name: str = "vishnu";
            let msg: RawStr = String.concat("hello ", name);
            defer msg.free();
            out_greeting = msg.asStr();

            // Per-request Arena bump allocation + reset + destroy
            let mut arena: Arena = Arena.new(1024);
            defer arena.destroy();
            let req_p: *Person = arena.alloc<Person>(2);
            req_p[0].age = 19;
            req_p[1].age = 21;
            out_arena_total = req_p[0].age + req_p[1].age;
            arena.reset();

            // Flattened embed structs inside manual heap memory
            let players: *RawPlayer = Memory.alloc<RawPlayer>(2);
            defer Memory.free(players);
            players[0].x = 10;
            players[0].y = 20;
            players[0].hp = 100;
            players[1].x = 30;
            players[1].y = 40;
            players[1].hp = 85;
            out_embed_sum = players[0].x + players[0].hp + players[1].y + players[1].hp;

            // FixedBuffer scratch allocator
            let mut scratch: [32]u8 = [];
            let mut fb: FixedBuffer = FixedBuffer.init(scratch);
            let fptr: ?*i32 = fb.alloc<i32>(2);
            if (fptr != null) {
                fptr[0] = 33;
                fptr[1] = 44;
                out_fb_sum = fptr[0] + fptr[1];
            }

            // RawVec<i32>
            let mut vec: RawVec<i32> = RawVec.init<i32>();
            defer vec.free();
            vec.push(5);
            vec.push(15);
            out_vec_len = vec.len;
        }

        // Stack-allocated structs outside raw block
        let stack_p = Person { name: "local_user", age: 42 };
        out_stack_name = stack_p.name;
        out_stack_age = stack_p.age;

        // errdefer frees owned manual pointer on throw, preserves on success
        try {
            let _dropped = allocOwnedPacket(true);
        } catch (e) {
            out_errdefer_caught = true;
        }

        raw {
            let owned: ?*i32 = allocOwnedPacket(false);
            if (owned != null) {
                defer Memory.free(owned);
                out_owned_val = owned[0];
            }
        }

        out_leaks = DebugAllocator.leakCount();
    "#;

    let tokens = lex(source);
    let stmts = Parser::new(tokens).parse().unwrap();
    assert!(check_program(&stmts).is_ok(), "Typecheck failed: {:?}", check_program(&stmts));

    let _guard = DebugAllocTestGuard;
    jit::init_jit_hooks();

    for (use_jit, threshold) in [(false, 20usize), (true, 0usize)] {
        jit::reset_jit_state();
        gc_free_all();
        eronom_core::debug_alloc::set_enabled(true);
        eronom_core::debug_alloc::reset();

        let function = Compiler::new().compile(&stmts).unwrap();
        let mut vm = VM::new();
        vm.use_jit = use_jit;
        vm.jit_threshold = threshold;
        vm.run(function).unwrap();

        assert_eq!(vm.get_global("out_packets").unwrap().as_number(), 1.0);
        assert_eq!(vm.get_global("out_p0_name").unwrap().as_str().unwrap(), "vishnu");
        assert_eq!(vm.get_global("out_p0_age").unwrap().as_number(), 25.0);
        assert_eq!(vm.get_global("out_p1_name").unwrap().as_str().unwrap(), "arjun");
        assert_eq!(vm.get_global("out_p1_age").unwrap().as_number(), 30.0);
        assert_eq!(vm.get_global("out_stack_name").unwrap().as_str().unwrap(), "local_user");
        assert_eq!(vm.get_global("out_stack_age").unwrap().as_number(), 42.0);
        assert_eq!(vm.get_global("out_greeting").unwrap().as_str().unwrap(), "hello vishnu");
        assert_eq!(vm.get_global("out_arena_total").unwrap().as_number(), 40.0);
        assert_eq!(vm.get_global("out_embed_sum").unwrap().as_number(), 235.0);
        assert_eq!(vm.get_global("out_fb_sum").unwrap().as_number(), 77.0);
        assert_eq!(vm.get_global("out_vec_len").unwrap().as_number(), 2.0);
        assert!(vm.get_global("out_errdefer_caught").unwrap().as_boolean());
        assert_eq!(vm.get_global("out_owned_val").unwrap().as_number(), 77.0);
        assert_eq!(vm.get_global("out_leaks").unwrap().as_number(), 0.0);
        assert_eq!(eronom_core::debug_alloc::live_count(), 0);
    }
}

#[test]
fn test_cli_check_and_debug_alloc_e2e() {
    let bin = env!("CARGO_BIN_EXE_eronom");
    let tmp_dir = std::env::temp_dir();

    let ok_script = tmp_dir.join("eronom_e2e_cli_ok.er");
    let ok_src = r#"
struct Person {
    name: str,
    age: i32,
}

raw {
    let people: *Person = Memory.alloc<Person>(2);
    defer Memory.free(people);
    people.name = "vishnu";
    people.age = 25;
    people[1].name = "arjun";
    people[1].age = 30;

    let msg: RawStr = String.concat("hello ", people.name);
    defer msg.free();
    print(msg);
    print(people[1].age);
}
"#;
    std::fs::write(&ok_script, ok_src).unwrap();

    // Verify `eronom check --json` succeeds cleanly.
    let parsed = parse_and_resolve_imports(&ok_script).unwrap();
    assert!(check_program(&parsed).is_ok());

    let check_out = Command::new(bin)
        .args(["check", ok_script.to_str().unwrap(), "--json"])
        .output()
        .expect("Failed to execute eronom check");
    assert!(
        check_out.status.success(),
        "eronom check failed: {}",
        String::from_utf8_lossy(&check_out.stderr)
    );
    let check_stdout = String::from_utf8_lossy(&check_out.stdout);
    assert!(
        check_stdout.contains("\"status\": \"ok\""),
        "Unexpected check JSON output: {}",
        check_stdout
    );

    // Verify `eronom --debug-alloc` runs cleanly with zero leaks.
    let run_ok = Command::new(bin)
        .args(["--debug-alloc", ok_script.to_str().unwrap()])
        .output()
        .expect("Failed to execute eronom --debug-alloc");
    let _ = std::fs::remove_file(&ok_script);
    assert!(
        run_ok.status.success(),
        "eronom --debug-alloc unexpectedly failed: {}",
        String::from_utf8_lossy(&run_ok.stderr)
    );
    let run_stdout = String::from_utf8_lossy(&run_ok.stdout).replace("\r\n", "\n");
    assert_eq!(run_stdout, "hello vishnu\n30\n");

    // Verify `eronom --debug-alloc` catches a manual memory leak and exits non-zero.
    let leak_script = tmp_dir.join("eronom_e2e_cli_leak.er");
    let leak_src = r#"
raw {
    let leaked: *i32 = Memory.alloc<i32>(8);
    leaked[0] = 123;
}
"#;
    std::fs::write(&leak_script, leak_src).unwrap();
    let run_leak = Command::new(bin)
        .args(["--debug-alloc", leak_script.to_str().unwrap()])
        .output()
        .expect("Failed to run leak script");
    let _ = std::fs::remove_file(&leak_script);
    assert!(
        !run_leak.status.success(),
        "Expected eronom --debug-alloc to report leak and exit non-zero"
    );
    let leak_stderr = String::from_utf8_lossy(&run_leak.stderr);
    assert!(
        leak_stderr.contains("leaked allocation"),
        "Expected leak report on stderr, got: {}",
        leak_stderr
    );
}
