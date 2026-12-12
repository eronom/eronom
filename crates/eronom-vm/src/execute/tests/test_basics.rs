use crate::vm::execute::types::VM;
use crate::vm::value::Value;
use crate::vm::gc::{gc_free_all, gc_allocate, gc_with_state, GC_NEEDS_STEP, GcPhase, GcData};
use crate::vm::compiler::Compiler;
use std::sync::atomic::Ordering;

pub fn run_code(source: &str) -> Result<VM, String> {
    let _lock = crate::vm::gc::TEST_GC_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    crate::jit::init_jit_hooks();
    crate::jit::reset_jit_state();
    gc_free_all();
    let tokens = crate::frontend::lex(source);
    let mut parser = crate::frontend::Parser::new(tokens);
    let stmts = parser.parse().map_err(|e| e.to_string())?;
    let compiler = Compiler::new();
    let function = compiler.compile(&stmts)?;
    
    let mut vm = VM::new();
    vm.use_jit = true;
    vm.run(function)?;

    let mut jit_globals = std::collections::HashMap::new();
    for (k, v) in &vm.globals {
        jit_globals.insert(k.clone(), v.to_string());
    }

    // Clean up JIT allocations before running Interpreter
    crate::jit::reset_jit_state();
    gc_free_all();

    // Recompile to get fresh constants for the Interpreter run
    let tokens = crate::frontend::lex(source);
    let mut parser = crate::frontend::Parser::new(tokens);
    let stmts = parser.parse().map_err(|e| e.to_string())?;
    let compiler = Compiler::new();
    let function_interp = compiler.compile(&stmts)?;

    let mut vm_interp = VM::new();
    vm_interp.use_jit = false;
    vm_interp.run(function_interp)?;

    for (k, v_interp) in &vm_interp.globals {
        let v_jit_str = jit_globals.get(k).expect("Missing global in JIT");
        assert_eq!(v_jit_str, &v_interp.to_string(), "Global mismatch for '{}': JIT={}, Interpreter={}", k, v_jit_str, v_interp);
    }

    Ok(vm_interp)
}

#[test]
fn test_arithmetic() {
    let vm = run_code("let res = 5 + 10 * 2").unwrap();
    assert_eq!(vm.get_global("res").unwrap().as_number(), 25.0);
}

#[test]
fn test_logical() {
    let vm = run_code("let res1 = true and false\nlet res2 = false or true").unwrap();
    assert_eq!(vm.get_global("res1").unwrap().as_boolean(), false);
    assert_eq!(vm.get_global("res2").unwrap().as_boolean(), true);
}

#[test]
fn test_for_loop() {
    let vm = run_code("let sum = 0\nfor i in 1..5 {\n  sum = sum + i\n}").unwrap();
    assert_eq!(vm.get_global("sum").unwrap().as_number(), 10.0);
}

#[test]
fn test_if_else() {
    let vm = run_code("let res = 0\nif (1 < 2) {\n  res = 10\n} else {\n  res = 20\n}").unwrap();
    assert_eq!(vm.get_global("res").unwrap().as_number(), 10.0);
}

#[test]
fn test_function_call() {
    let vm = run_code("let add = (a, b) => {\n  return a + b\n}\nlet res = add(3, 4)").unwrap();
    assert_eq!(vm.get_global("res").unwrap().as_number(), 7.0);
}

#[test]
fn test_function_declaration() {
    let vm = run_code("fn add(a, b) {\n  return a + b\n}\nlet res = add(3, 4)\nlet res2 = (fn(x) { return x * 2 })(5)").unwrap();
    assert_eq!(vm.get_global("res").unwrap().as_number(), 7.0);
    assert_eq!(vm.get_global("res2").unwrap().as_number(), 10.0);
}

#[test]
fn test_recursion() {
    let vm = run_code("let fib = (n) => {\n  if (n < 2) { return n }\n  return fib(n - 1) + fib(n - 2)\n}\nlet res = fib(5)").unwrap();
    assert_eq!(vm.get_global("res").unwrap().as_number(), 5.0);
}

#[test]
fn test_array() {
    let vm = run_code("let arr = [10, 20]\narr.push(30)\nlet l = arr.length\nlet val = arr[1]").unwrap();
    assert_eq!(vm.get_global("l").unwrap().as_number(), 3.0);
    assert_eq!(vm.get_global("val").unwrap().as_number(), 20.0);
}

#[test]
fn test_object() {
    let vm = run_code("let obj = { x: 100 }\nobj.x = 200\nlet val = obj.x").unwrap();
    assert_eq!(vm.get_global("val").unwrap().as_number(), 200.0);
}

#[test]
fn test_struct() {
    let vm = run_code("struct Player {\n  name: string,\n  age: int,\n}\nlet p : Player = {\n  name: \"Vishnu\",\n  age: 25,\n}\nlet val = p.name").unwrap();
    assert_eq!(vm.get_global("val").unwrap().as_str().unwrap(), "Vishnu");
}

#[test]
fn test_struct_type_safety() {
    let code = "struct Player {\n  name: string,\n  age: int,\n}\nlet p : Player = {\n  name: 67,\n  age: 25,\n}";
    let res = run_code(code);
    match res {
        Err(err) => {
            assert!(err.contains("Expected type \"string\" but got 67"));
        }
        Ok(_) => {
            panic!("Expected type error but code compiled successfully");
        }
    }
}

#[test]
fn test_struct_mutation() {
    let vm = run_code("struct Player {\n  name: string,\n  age: int,\n}\nlet p : Player = {\n  name: \"Vishnu\",\n  age: 25,\n}\np.age = 26\nlet val = p.age").unwrap();
    assert_eq!(vm.get_global("val").unwrap().as_number(), 26.0);
}

#[test]
fn test_struct_methods() {
    let vm = run_code("struct Player {\n  name: string,\n  age: int,\n  fn printPlayer() {\n    return this.name\n  }\n}\nlet p : Player = {\n  name: \"Vishnu\",\n  age: 25,\n}\nlet val = p.printPlayer()").unwrap();
    assert_eq!(vm.get_global("val").unwrap().as_str().unwrap(), "Vishnu");
}

#[test]
fn test_struct_nested_typecheck() {
    let code = "struct Position {\n  x: int,\n  y: int,\n}\nstruct Player {\n  pos: Position,\n  name: string,\n}\nlet position : Position = {\n  x: 10,\n  y: 20,\n}\nlet p : Player = {\n  pos: position,\n  name: \"Eronom\",\n}\nlet val = p.pos.x";
    let vm = run_code(code).unwrap();
    assert_eq!(vm.get_global("val").unwrap().as_number(), 10.0);
}

#[test]
fn test_struct_composition() {
    let code = "struct Position {\n  x: int,\n  y: int,\n  fn printPos() {\n    return this.x\n  }\n}\nstruct Parent {\n  fn getVal() {\n    return 100\n  }\n}\nstruct Player embed Position, Parent {\n  name: string,\n  fn printPlayer() {\n    return this.name\n  }\n  fn getVal() {\n    return super.getVal() + 5\n  }\n}\nlet p : Player = {\n  x: 10,\n  y: 20,\n  name: \"Eronom\",\n}\nlet val_x = p.printPos()\nlet val_name = p.printPlayer()\nlet val_super = p.getVal()";
    let vm = run_code(code).unwrap();
    assert_eq!(vm.get_global("val_x").unwrap().as_number(), 10.0);
    assert_eq!(vm.get_global("val_name").unwrap().as_str().unwrap(), "Eronom");
    assert_eq!(vm.get_global("val_super").unwrap().as_number(), 105.0);
}

#[test]
fn test_interfaces() {
    let code = "interface Barker {\n  name: string,\n  fn bark()\n}\nstruct Dog {\n  name: string,\n  age: int,\n  fn bark() {\n    return \"Woof! \" + this.name\n  }\n}\nlet pet: Barker = Dog({\n  name: \"Rex\",\n  age: 3,\n})\nlet message = pet.bark()";
    let vm = run_code(code).unwrap();
    assert_eq!(vm.get_global("message").unwrap().as_str().unwrap(), "Woof! Rex");
}

#[test]
fn test_interfaces_invalid() {
    let code = "interface Barker {\n  name: string,\n  fn bark()\n}\nstruct Cat {\n  name: string,\n  age: int\n}\nlet pet: Barker = Cat({\n  name: \"Whiskers\",\n  age: 2,\n})";
    let result = run_code(code);
    assert!(result.is_err());
    assert!(result.err().unwrap().contains("does not implement interface"));
}

#[test]
fn test_struct_new_constructor_syntax() {
    let code = r#"
        struct Dog {
            name: string,
            age: int
        }

        const d = Dog()
        let val_d_name = d.name

        user1 := Dog("Eronom")
        let val_u1_name = user1.name
        let val_u1_age = user1.age

        const user2 = Dog({ name: "Eronom" })
        let val_u2_name = user2.name

        let user3 : Dog = []
        let val_u3_name = user3.name

        let user4 : Dog = [{}]
        let val_u4_name = user4[0].name

        user5 := Dog([ { name: "A" }, { name: "B" } ])
        let val_u5_name0 = user5[0].name
        let val_u5_name1 = user5[1].name
    "#;
    let vm = run_code(code).unwrap();
    assert!(vm.get_global("val_d_name").unwrap().is_null());
    assert_eq!(vm.get_global("val_u1_name").unwrap().as_str().unwrap(), "Eronom");
    assert!(vm.get_global("val_u1_age").unwrap().is_null());
    assert_eq!(vm.get_global("val_u2_name").unwrap().as_str().unwrap(), "Eronom");
    assert!(vm.get_global("val_u3_name").unwrap().is_null());
    assert!(vm.get_global("val_u4_name").unwrap().is_null());
    assert_eq!(vm.get_global("val_u5_name0").unwrap().as_str().unwrap(), "A");
    assert_eq!(vm.get_global("val_u5_name1").unwrap().as_str().unwrap(), "B");
}

#[test]
fn test_incremental_garbage_collector() {
    let _lock = crate::vm::gc::TEST_GC_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    gc_free_all();

    let parent_ptr = gc_allocate(GcData::Array(crate::vm::gc::gc_vec_new()));
    let parent = Value::array(parent_ptr);

    let garbage_ptr = gc_allocate(GcData::Array(crate::vm::gc::gc_vec_new()));
    let _garbage = Value::array(garbage_ptr);

    let mut vm = VM::new();
    vm.stack.push(parent);

    assert_eq!(gc_with_state(|s| s.phase), GcPhase::Pause);

    for _ in 0..10000 {
        gc_allocate(GcData::Array(crate::vm::gc::gc_vec_new()));
    }

    vm.gc_step();
    assert_eq!(gc_with_state(|s| s.phase), GcPhase::Mark);

    while gc_with_state(|s| s.phase) != GcPhase::Sweep {
        vm.gc_step();
    }

    while gc_with_state(|s| s.phase) == GcPhase::Sweep {
        vm.gc_step();
    }

    assert_eq!(gc_with_state(|s| s.phase), GcPhase::Pause);

    let mut found_parent = false;
    let mut found_garbage = false;
    unsafe {
        let mut curr = gc_with_state(|s| s.head);
        while !curr.is_null() {
            if curr == parent_ptr {
                found_parent = true;
            }
            if curr == garbage_ptr {
                found_garbage = true;
            }
            curr = (*curr).next;
        }
    }
    assert!(found_parent, "Parent should be alive");
    assert!(!found_garbage, "Garbage should be collected");

    gc_free_all();
}

#[test]
fn test_gc_stack_roots_deep_no_truncation() {
    let _lock = crate::vm::gc::TEST_GC_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    gc_free_all();

    let mut vm = VM::new();
    // Fill stack with 500 null values (> 256)
    for _ in 0..500 {
        vm.stack.push(Value::null());
    }

    // Place a live object at slot 450 (which would have been ignored by 256 truncation)
    let deep_ptr = gc_allocate(GcData::Array(crate::vm::gc::gc_vec_from_slice(&[Value::number(42.0)])));
    vm.stack[450] = Value::array(deep_ptr);

    let garbage_ptr = gc_allocate(GcData::Array(crate::vm::gc::gc_vec_from_slice(&[Value::number(999.0)])));
    let _garbage = Value::array(garbage_ptr);

    // Run full GC collection
    vm.collect_garbage();

    let mut found_deep = false;
    let mut found_garbage = false;
    unsafe {
        let mut curr = gc_with_state(|s| s.head);
        while !curr.is_null() {
            if curr == deep_ptr {
                found_deep = true;
            }
            if curr == garbage_ptr {
                found_garbage = true;
            }
            curr = (*curr).next;
        }
    }
    assert!(found_deep, "Deep stack object (>256 slots) MUST be kept alive");
    assert!(!found_garbage, "Unreferenced garbage object must be reclaimed");

    gc_free_all();
}

#[test]
fn test_gc_string_cache_sweep() {
    let _lock = crate::vm::gc::TEST_GC_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    gc_free_all();

    let mut vm = VM::new();

    let live_ptr = crate::vm::gc::intern_string("live_constant_identifier");
    let _dead_ptr = crate::vm::gc::intern_string("transient_dead_identifier");

    // Reference live_ptr in global variables
    vm.globals.insert("live_id".into(), Value::string(live_ptr));

    // Ensure both are in cache initially
    crate::vm::gc::STRING_CACHE.with(|cache| {
        let c = cache.borrow();
        assert!(c.contains_key("live_constant_identifier"));
        assert!(c.contains_key("transient_dead_identifier"));
    });

    // Run GC collection
    vm.collect_garbage();

    // Verify cache sweeping: live retained, dead evicted
    crate::vm::gc::STRING_CACHE.with(|cache| {
        let c = cache.borrow();
        assert!(c.contains_key("live_constant_identifier"), "Live interned string must be retained");
        assert!(!c.contains_key("transient_dead_identifier"), "Dead interned string must be evicted");
    });

    // Verify that re-interning live string returns identical pointer
    let live_ptr_2 = crate::vm::gc::intern_string("live_constant_identifier");
    assert_eq!(live_ptr, live_ptr_2);

    gc_free_all();
}

#[test]
fn test_gc_atomic_flag() {
    let _lock = crate::vm::gc::TEST_GC_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    gc_free_all();

    assert_eq!(GC_NEEDS_STEP.load(Ordering::Relaxed), false);

    let threshold = gc_with_state(|s| s.alloc_threshold);
    for _ in 0..threshold {
        gc_allocate(GcData::Array(crate::vm::gc::gc_vec_new()));
    }

    assert_eq!(GC_NEEDS_STEP.load(Ordering::Relaxed), true);

    let mut vm = VM::new();
    vm.collect_garbage();

    assert_eq!(GC_NEEDS_STEP.load(Ordering::Relaxed), false);

    gc_free_all();
}

#[test]
fn test_allocator_arena_struct_shape_churn() {
    let source = "
        struct Point { x: int, y: int }
        let sum = 0
        for i in 0..500 {
            let p = Point { x: i, y: i + 1 }
            let obj = { a: i, b: i * 2, c: i + 3 }
            obj.c = obj.c + 1
            sum = sum + p.x + p.y + obj.a + obj.b + obj.c
        }
    ";
    let vm = run_code(source).unwrap();
    let expected: f64 = (0..500).map(|i| (i + (i + 1) + i + (i * 2) + (i + 4)) as f64).sum();
    assert_eq!(vm.get_global("sum").unwrap().as_number(), expected);

    let _lock = crate::vm::gc::TEST_GC_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    gc_free_all();
}

#[test]
fn test_allocator_slab_long_strings_and_arrays() {
    let source = "
        let acc = 0
        let arr = []
        for i in 0..200 {
            let long_str = \"eronom_slab_heap_string_exceeding_31_bytes_\" + i
            arr.push(long_str)
            if (arr.length > 32) {
                arr.shift()
            }
            acc = acc + long_str.length
        }
        arr.unshift(\"eronom_head_entry_longer_than_31_bytes_001\")
        let final_len = arr.length
    ";
    let vm = run_code(source).unwrap();
    assert_eq!(vm.get_global("final_len").unwrap().as_number(), 33.0);
    assert!(vm.get_global("acc").unwrap().as_number() > 8000.0);

    let _lock = crate::vm::gc::TEST_GC_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    gc_free_all();
}

#[test]
fn test_zero_arc_promise_pair_high_volume() {
    let _lock = crate::vm::gc::TEST_GC_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    gc_free_all();

    let source = "
        let total = 0
        for i in 0..100 {
            const pair = createPromisePair()
            setTimeout((resolve, v) => {
                resolve(v)
            }, 0, pair.resolve, i)
            let x = futureAwait(pair.promise)
            total = total + x
        }
    ";
    let tokens = crate::frontend::lex(source);
    let mut parser = crate::frontend::Parser::new(tokens);
    let stmts = parser.parse().unwrap();
    let compiler = crate::vm::compiler::Compiler::new();
    let function = compiler.compile(&stmts).unwrap();
    let mut vm = VM::new();
    vm.register_global("setTimeout", Value::native_function(crate::vm::er_http::native_set_timeout));
    vm.register_global("futureAwait", Value::native_function(crate::vm::er_http::native_future_await));
    vm.register_global("createPromisePair", Value::native_function(crate::vm::er_http::native_create_promise_pair));
    vm.use_jit = true;
    vm.run(function).unwrap();
    vm.run_event_loop().unwrap();

    assert_eq!(vm.get_global("total").unwrap().as_number(), 4950.0);
    gc_free_all();
}

#[test]
fn test_short_var_decl_colon_equal() {
    let source = r#"
        count := 5
        count = count + 10

        msg := "hello"
        msg = msg + " eronom"

        fn make_counter(start) {
            cur := start
            return fn() {
                cur = cur + 1
                return cur
            }
        }

        counter := make_counter(10)
        c1 := counter()
        c2 := counter()

        // Local scoping and re-declaration matching `let`
        outer := 1
        {
            outer := 99
            inner := outer + 1
        }
        after_block := outer
        outer := 200
    "#;
    let vm = run_code(source).unwrap();
    assert_eq!(vm.get_global("count").unwrap().as_number(), 15.0);
    assert_eq!(vm.get_global("msg").unwrap().as_str().unwrap(), "hello eronom");
    assert_eq!(vm.get_global("c1").unwrap().as_number(), 11.0);
    assert_eq!(vm.get_global("c2").unwrap().as_number(), 12.0);
    assert_eq!(vm.get_global("after_block").unwrap().as_number(), 1.0);
    assert_eq!(vm.get_global("outer").unwrap().as_number(), 200.0);
}

#[test]
fn test_undeclared_assignment_fails() {
    let source = "x = 5";
    for use_jit in [true, false] {
        let _lock = crate::vm::gc::TEST_GC_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        crate::jit::init_jit_hooks();
        crate::jit::reset_jit_state();
        gc_free_all();

        let tokens = crate::frontend::lex(source);
        let mut parser = crate::frontend::Parser::new(tokens);
        let stmts = parser.parse().unwrap();
        let compiler = Compiler::new();
        let function = compiler.compile(&stmts).unwrap();

        let mut vm = VM::new();
        vm.use_jit = use_jit;
        let err = vm.run(function).expect_err("Expected undeclared variable error");
        assert!(
            err.contains("not declared") && err.contains(":="),
            "Unexpected error for use_jit={}: {}",
            use_jit,
            err
        );
        crate::jit::reset_jit_state();
        gc_free_all();
    }
}

#[test]
fn test_defer_and_errdefer_execution_semantics() {
    let source = r#"
        let log = ""
        fn push_log(item) {
            if (log == "") {
                log = item
            } else {
                log = log + "," + item
            }
        }

        fn test_lifo_and_return() {
            let x = 10
            defer push_log("d1:" + x)
            defer {
                x = 999
                push_log("d2")
            }
            return x
        }
        let ret_val = test_lifo_and_return()

        for i in 0..4 {
            defer push_log("loop:" + i)
            if (i == 1) {
                continue
            }
            if (i == 2) {
                break
            }
            push_log("body:" + i)
        }

        fn may_fail(should_fail) {
            defer push_log("always")
            errdefer push_log("on_err")
            if (should_fail) {
                throw "boom"
            }
            return 7
        }

        let ok_res = may_fail(false)
        try {
            may_fail(true)
        } catch (e) {
            push_log("caught:" + e)
        }
    "#;
    let vm = run_code(source).unwrap();
    assert_eq!(vm.get_global("ret_val").unwrap().as_number(), 10.0);
    assert_eq!(vm.get_global("ok_res").unwrap().as_number(), 7.0);
    assert_eq!(
        vm.get_global("log").unwrap().as_str().unwrap(),
        "d2,d1:999,body:0,loop:0,loop:1,loop:2,always,on_err,always,caught:boom"
    );
}

#[test]
fn test_raw_pointer_vm_and_jit_parity() {
    let source = r#"
        struct Stats {
            packets_processed: int,
        }

        struct Person {
            name: str,
            age: i32,
        }

        fn processNetworkPacket(buffer_size: int): Stats {
            let mut stats: Stats = Stats { packets_processed: 0 };

            raw {
                let ptr: *i32 = Memory.alloc(buffer_size);
                defer Memory.free(ptr);

                ptr[0] = 0x12345678;
                ptr[1] = 100;

                let magic: i32 = ptr[0];
                let val2: i32 = *(ptr + 1);
                if (magic == 0x12345678 && val2 == 100) {
                    stats.packets_processed += 1;
                }
            }

            return stats;
        }

        let s = processNetworkPacket(64);
        let pkt_count = s.packets_processed;

        let mut p0_name = "";
        let mut p0_age = 0;
        let mut p1_name = "";
        let mut p1_age = 0;
        let mut typed_val = 0;
        let mut null_ok = false;

        raw {
            let people: *Person = Memory.alloc(2 * sizeof(Person));
            defer Memory.free(people);

            people.name = "vishnu";
            people.age = 25;
            people[1].name = "arjun";
            people[1].age = 30;

            p0_name = people.name;
            p0_age = people.age;
            p1_name = people[1].name;
            p1_age = people[1].age;

            let typed_buf: *i32 = Memory.alloc<i32>(4);
            defer Memory.free(typed_buf);
            typed_buf[2] = 777;
            typed_val = typed_buf[2];

            let opt: ?*i32 = null;
            if (opt == null) {
                null_ok = true;
            }
        }

        let local_p = Person { name: "stack_ok", age: 9 };
        let local_name = local_p.name;
        let local_age = local_p.age;

        let mut counter: i32 = 10;
        raw {
            let cp: *i32 = &counter;
            *cp = 42;
        }
        let final_counter = counter;
    "#;

    let vm = run_code(source).unwrap();
    assert_eq!(vm.get_global("pkt_count").unwrap().as_number(), 1.0);
    assert_eq!(vm.get_global("p0_name").unwrap().as_str().unwrap(), "vishnu");
    assert_eq!(vm.get_global("p0_age").unwrap().as_number(), 25.0);
    assert_eq!(vm.get_global("p1_name").unwrap().as_str().unwrap(), "arjun");
    assert_eq!(vm.get_global("p1_age").unwrap().as_number(), 30.0);
    assert_eq!(vm.get_global("typed_val").unwrap().as_number(), 777.0);
    assert!(vm.get_global("null_ok").unwrap().as_boolean());
    assert_eq!(vm.get_global("local_name").unwrap().as_str().unwrap(), "stack_ok");
    assert_eq!(vm.get_global("local_age").unwrap().as_number(), 9.0);
    assert_eq!(vm.get_global("final_counter").unwrap().as_number(), 42.0);

    // Explicitly verify eager Cranelift JIT (`jit_threshold = 0`) and null-deref error parity.
    for (use_jit, threshold) in [(false, 20usize), (true, 0usize)] {
        let _lock = crate::vm::gc::TEST_GC_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        crate::jit::init_jit_hooks();
        crate::jit::reset_jit_state();
        gc_free_all();

        let tokens = crate::frontend::lex(source);
        let mut parser = crate::frontend::Parser::new(tokens);
        let stmts = parser.parse().unwrap();
        let function = Compiler::new().compile(&stmts).unwrap();
        let mut mode_vm = VM::new();
        mode_vm.use_jit = use_jit;
        mode_vm.jit_threshold = threshold;
        mode_vm.run(function).unwrap();
        assert_eq!(mode_vm.get_global("pkt_count").unwrap().as_number(), 1.0);
        assert_eq!(mode_vm.get_global("final_counter").unwrap().as_number(), 42.0);
        crate::jit::reset_jit_state();
        gc_free_all();

        // Null pointer dereference reports an error cleanly under both modes.
        let bad_src = r#"
            raw {
                let p: ?*i32 = null;
                let x = p[0];
            }
        "#;
        let bad_toks = crate::frontend::lex(bad_src);
        let bad_stmts = crate::frontend::Parser::new(bad_toks).parse().unwrap();
        let bad_fn = Compiler::new().compile(&bad_stmts).unwrap();
        let mut bad_vm = VM::new();
        bad_vm.use_jit = use_jit;
        bad_vm.jit_threshold = threshold;
        let err = bad_vm.run(bad_fn).expect_err("Expected null deref error");
        assert!(err.contains("Null pointer dereference"), "Got: {}", err);
        crate::jit::reset_jit_state();
        gc_free_all();
    }
}

#[test]
fn test_allocators_containers_and_debug_alloc_parity() {
    struct DebugAllocGuard;
    impl Drop for DebugAllocGuard {
        fn drop(&mut self) {
            eronom_core::debug_alloc::set_enabled(false);
            eronom_core::debug_alloc::reset();
        }
    }

    let source = r#"
        import { pageSize, alignForward } from "std/mem"

        struct Item {
            id: i32,
            val: i64,
        }

        let mut out_greeting = "";
        let mut out_from_slice = "";
        let mut out_arena_sum = 0;
        let mut out_arena_reused = 0;
        let mut out_fb_oom = false;
        let mut out_fb_reset_val = 0;
        let mut out_vec_len = 0;
        let mut out_vec_sum = 0;
        let mut out_vec_pop = 0;
        let mut out_item_id = 0;
        let mut out_realloc_ok = false;
        let mut out_move_ok = false;
        let mut out_leaks = 999;

        raw {
            DebugAllocator.reset();

            let msg: RawStr = String.concat("hello ", "eronom");
            out_greeting = msg.asStr();
            msg.free();

            let bytes: *u8 = Memory.alloc(5);
            defer Memory.free(bytes);
            bytes[0] = 65; // 'A'
            bytes[1] = 66; // 'B'
            bytes[2] = 67; // 'C'
            bytes[3] = 68; // 'D'
            bytes[4] = 69; // 'E'
            Memory.move(bytes + 1, bytes, 3); // "AABCE"
            if (bytes[0] == 65 && bytes[1] == 65 && bytes[2] == 66 && bytes[3] == 67) {
                out_move_ok = true;
            }
            let slice_str: RawStr = String.fromSlice(bytes[0..4]);
            out_from_slice = slice_str.asStr();
            slice_str.free();

            // Memory.realloc growth preserving existing contents
            let mut rbuf: *i32 = Memory.alloc<i32>(2);
            rbuf[0] = 11;
            rbuf[1] = 22;
            rbuf = Memory.realloc<i32>(rbuf, 4);
            rbuf[2] = 33;
            rbuf[3] = 44;
            if (rbuf[0] == 11 && rbuf[1] == 22 && rbuf[2] == 33 && rbuf[3] == 44) {
                out_realloc_ok = true;
            }
            Memory.free(rbuf);

            // Arena slab chaining, reset, and destroy
            let mut arena: Arena = Arena.new(64);
            let a1: *i64 = arena.alloc<i64>(6); // 48 bytes
            a1[0] = 100;
            a1[5] = 200;
            let a2: *i64 = arena.alloc<i64>(6); // triggers chained slab
            a2[0] = 300;
            out_arena_sum = a1[0] + a1[5] + a2[0];
            arena.reset();
            let a3: *i64 = arena.alloc<i64>(2);
            a3[0] = 777;
            out_arena_reused = a3[0];
            arena.destroy();

            // FixedBuffer stack backing + OOM null return + reset
            let mut stack_buf: [16]u8 = [];
            let mut fb: FixedBuffer = FixedBuffer.init(stack_buf);
            let p1: ?*i64 = fb.alloc<i64>(1);
            let p2: ?*i64 = fb.alloc<i64>(1);
            let p3: ?*i64 = fb.alloc<i64>(1);
            if (p3 == null) {
                out_fb_oom = true;
            }
            fb.reset();
            let p4: ?*i64 = fb.alloc<i64>(1);
            if (p4 != null) {
                *p4 = 909;
                out_fb_reset_val = *p4;
            }

            // RawVec<i32> dynamic growth, indexing, pop, and free
            let mut vec: RawVec<i32> = RawVec.withCapacity<i32>(2);
            vec.push(10);
            vec.push(20);
            vec.push(30);
            vec.push(40);
            vec[1] = 25;
            out_vec_len = vec.len;
            out_vec_sum = vec[0] + vec[1] + vec[2];
            out_vec_pop = vec.pop();
            vec.free();

            // RawVec<Item> with unmanaged struct elements
            let mut items: RawVec<Item> = RawVec.init<Item>();
            let item0: Item = Item { id: 55, val: 1234 };
            items.push(item0);
            out_item_id = items[0].id;
            items.free();
        }
        out_leaks = DebugAllocator.leakCount();
        let mem_page = pageSize();
        let mem_aligned = alignForward(13, 8);
    "#;

    let _lock = crate::vm::gc::TEST_GC_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _guard = DebugAllocGuard;
    crate::jit::init_jit_hooks();

    for (use_jit, threshold) in [(false, 20usize), (true, 0usize)] {
        crate::jit::reset_jit_state();
        gc_free_all();
        eronom_core::debug_alloc::set_enabled(true);
        eronom_core::debug_alloc::reset();

        let std_path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../std/mem.er");
        let _ = std_path;
        let stmts = {
            let tokens = crate::frontend::lex(source);
            let mut parser = crate::frontend::Parser::new(tokens);
            let parsed = parser.parse().unwrap();
            // Filter std/mem import locally for unit parse or resolve against workspace root.
            let root_dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
            let tmp = std::env::temp_dir().join("eronom_phase6_vm_jit_test.er");
            let rewritten = source.replace(
                "import { pageSize, alignForward } from \"std/mem\"",
                &format!(
                    "import {{ pageSize, alignForward }} from \"{}\"",
                    root_dir.join("std/mem.er").display()
                ),
            );
            std::fs::write(&tmp, &rewritten).unwrap();
            let resolved = crate::frontend::parse_and_resolve_imports(&tmp).unwrap();
            let _ = std::fs::remove_file(&tmp);
            let _ = parsed;
            resolved
        };

        let function = Compiler::new().compile(&stmts).unwrap();
        let mut vm = VM::new();
        vm.use_jit = use_jit;
        vm.jit_threshold = threshold;
        vm.run(function).unwrap();

        assert_eq!(vm.get_global("out_greeting").unwrap().as_str().unwrap(), "hello eronom");
        assert_eq!(vm.get_global("out_from_slice").unwrap().as_str().unwrap(), "AABC");
        assert!(vm.get_global("out_realloc_ok").unwrap().as_boolean());
        assert!(vm.get_global("out_move_ok").unwrap().as_boolean());
        assert_eq!(vm.get_global("out_arena_sum").unwrap().as_number(), 600.0);
        assert_eq!(vm.get_global("out_arena_reused").unwrap().as_number(), 777.0);
        assert!(vm.get_global("out_fb_oom").unwrap().as_boolean());
        assert_eq!(vm.get_global("out_fb_reset_val").unwrap().as_number(), 909.0);
        assert_eq!(vm.get_global("out_vec_len").unwrap().as_number(), 4.0);
        assert_eq!(vm.get_global("out_vec_sum").unwrap().as_number(), 65.0);
        assert_eq!(vm.get_global("out_vec_pop").unwrap().as_number(), 40.0);
        assert_eq!(vm.get_global("out_item_id").unwrap().as_number(), 55.0);
        assert_eq!(vm.get_global("out_leaks").unwrap().as_number(), 0.0);
        assert_eq!(vm.get_global("mem_page").unwrap().as_number(), 4096.0);
        assert_eq!(vm.get_global("mem_aligned").unwrap().as_number(), 16.0);

        // Verify DebugAllocator catches leak, double-free, and use-after-free cleanly.
        eronom_core::debug_alloc::reset();
        let leak_src = r#"
            raw {
                let p: *i32 = Memory.alloc<i32>(4);
                p[0] = 1;
            }
        "#;
        let leak_stmts = crate::frontend::Parser::new(crate::frontend::lex(leak_src)).parse().unwrap();
        let leak_fn = Compiler::new().compile(&leak_stmts).unwrap();
        let mut leak_vm = VM::new();
        leak_vm.use_jit = use_jit;
        leak_vm.jit_threshold = threshold;
        leak_vm.run(leak_fn).unwrap();
        assert_eq!(eronom_core::debug_alloc::live_count(), 1);

        eronom_core::debug_alloc::reset();
        let df_src = r#"
            raw {
                let p: *i32 = Memory.alloc<i32>(2);
                Memory.free(p);
                Memory.free(p);
            }
        "#;
        let df_stmts = crate::frontend::Parser::new(crate::frontend::lex(df_src)).parse().unwrap();
        let df_fn = Compiler::new().compile(&df_stmts).unwrap();
        let mut df_vm = VM::new();
        df_vm.use_jit = use_jit;
        df_vm.jit_threshold = threshold;
        let df_err = df_vm.run(df_fn).expect_err("Expected double-free detection");
        assert!(df_err.contains("double-free"), "Got: {}", df_err);

        eronom_core::debug_alloc::reset();
        let uaf_src = r#"
            raw {
                let p: *i32 = Memory.alloc<i32>(2);
                p[0] = 9;
                Memory.free(p);
                let _x: i32 = p[0];
            }
        "#;
        let uaf_stmts = crate::frontend::Parser::new(crate::frontend::lex(uaf_src)).parse().unwrap();
        let uaf_fn = Compiler::new().compile(&uaf_stmts).unwrap();
        let mut uaf_vm = VM::new();
        uaf_vm.use_jit = use_jit;
        uaf_vm.jit_threshold = threshold;
        let uaf_err = uaf_vm.run(uaf_fn).expect_err("Expected use-after-free detection");
        assert!(uaf_err.contains("use-after-free"), "Got: {}", uaf_err);

        crate::jit::reset_jit_state();
        gc_free_all();
    }
}

#[test]
fn test_jit_multi_upvalue_get_set_and_close_upvalue() {
    let source = r#"
        const makeStore = (init, step) => {
            let unused = "guard";
            let label = "counter";
            let count = init;
            let bump = (delta) => {
                count = count + delta + step;
                return label + ":" + count + ":" + unused;
            };
            let getLabel = () => {
                return label;
            };
            return {
                bump: bump,
                getLabel: getLabel
            };
        };
        let store = makeStore(10, 2);
        let r1 = store.bump(5);
        let r2 = store.bump(3);
        let lbl = store.getLabel();
    "#;

    let _lock = crate::vm::gc::TEST_GC_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    crate::jit::init_jit_hooks();

    for (use_jit, threshold) in [(false, 20usize), (true, 0usize)] {
        crate::jit::reset_jit_state();
        gc_free_all();
        let stmts = crate::frontend::Parser::new(crate::frontend::lex(source)).parse().unwrap();
        let function = Compiler::new().compile(&stmts).unwrap();
        let mut vm = VM::new();
        vm.use_jit = use_jit;
        vm.jit_threshold = threshold;
        vm.run(function).unwrap();

        assert_eq!(vm.get_global("r1").and_then(|v| v.as_str()), Some("counter:17:guard"));
        assert_eq!(vm.get_global("r2").and_then(|v| v.as_str()), Some("counter:22:guard"));
        assert_eq!(vm.get_global("lbl").and_then(|v| v.as_str()), Some("counter"));

        crate::jit::reset_jit_state();
        gc_free_all();
    }
}
