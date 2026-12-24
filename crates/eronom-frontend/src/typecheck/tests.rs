use crate::frontend::lexer::lex;
use crate::frontend::parser::Parser;
use super::check_program;

fn parse_and_check(code: &str) -> Result<(), String> {
    let tokens = lex(code);
    let mut parser = Parser::new(tokens);
    let stmts = parser.parse().map_err(|e| format!("Parse error: {}", e))?;
    check_program(&stmts).map_err(|errs| {
        errs.into_iter()
            .map(|e| e.to_string())
            .collect::<Vec<_>>()
            .join("; ")
    })
}

#[test]
fn test_primitive_valid_and_invalid() {
    let valid_code = r#"
        let a: int = 42;
        let b: string = "hello";
        let c: bool = true;
        let d: float = 3.14;
    "#;
    assert!(parse_and_check(valid_code).is_ok());

    let invalid_code = r#"
        let x: string = 42;
    "#;
    assert!(parse_and_check(invalid_code).is_err());
}

#[test]
fn test_array_types() {
    let valid_code = r#"
        let nums: int[] = [1, 2, 3];
        let words: string[] = ["a", "b", "c"];
    "#;
    assert!(parse_and_check(valid_code).is_ok());

    let invalid_code = r#"
        let bad: int[] = ["hello", "world"];
    "#;
    assert!(parse_and_check(invalid_code).is_err());
}

#[test]
fn test_union_types() {
    let valid_code = r#"
        let id: string | int = "abc";
        id = 123;
    "#;
    assert!(parse_and_check(valid_code).is_ok());

    let invalid_code = r#"
        let id: string | int = true;
    "#;
    assert!(parse_and_check(invalid_code).is_err());
}

#[test]
fn test_nullable_types() {
    let valid_code = r#"
        let name: string? = null;
        name = "eronom";
    "#;
    assert!(parse_and_check(valid_code).is_ok());

    let invalid_code = r#"
        let name: string? = 100;
    "#;
    assert!(parse_and_check(invalid_code).is_err());
}

#[test]
fn test_type_alias() {
    let valid_code = r#"
        type Point = { x: int, y: int };
        let p: Point = { x: 10, y: 20 };

        type ID = string | int;
        let val: ID = 42;
    "#;
    if let Err(e) = parse_and_check(valid_code) {
        panic!("test_type_alias failed: {}", e);
    }
}

#[test]
fn test_enum() {
    let valid_code = r#"
        enum Direction { Up, Down, Left, Right };
        let dir: number = Direction.Up;
    "#;
    if let Err(e) = parse_and_check(valid_code) {
        panic!("test_enum failed: {}", e);
    }
}

#[test]
fn test_function_type_and_return() {
    let valid_code = r#"
        fn add(a: int, b: int): int {
            return a + b;
        }
        let res: int = add(5, 10);
    "#;
    assert!(parse_and_check(valid_code).is_ok());

    let invalid_code = r#"
        fn bad(a: int): string {
            return a;
        }
    "#;
    assert!(parse_and_check(invalid_code).is_err());
}

#[test]
fn test_type_narrowing() {
    let valid_typeof = r#"
        let val: string | int = "hello";
        if (typeof val == "string") {
            let s: string = val;
        }
    "#;
    assert!(parse_and_check(valid_typeof).is_ok());

    let valid_null_check = r#"
        let opt: string? = "hello";
        if (opt != null) {
            let s: string = opt;
        }
    "#;
    assert!(parse_and_check(valid_null_check).is_ok());
}

#[test]
fn test_type_assertion_as() {
    let valid_code = r#"
        let x: any = 42;
        let y: int = x as int;
    "#;
    if let Err(e) = parse_and_check(valid_code) {
        panic!("test_type_assertion_as failed: {}", e);
    }
}

#[test]
fn test_short_var_decl_and_undeclared_assignment() {
    let valid_code = r#"
        count := 5
        count = 10
        greeting := "hello"
        greeting = "world"
    "#;
    if let Err(e) = parse_and_check(valid_code) {
        panic!("test_short_var_decl valid case failed: {}", e);
    }

    let type_mismatch = r#"
        count := 5
        count = "oops"
    "#;
    assert!(parse_and_check(type_mismatch).is_err());

    let undeclared_assign = r#"
        undeclared_var = 5
    "#;
    let err = parse_and_check(undeclared_assign).expect_err("Expected undeclared variable error");
    assert!(err.contains("E0202"));
    assert!(err.contains("undeclared"));

    let invalid_let_colon_eq = r#"
        let x := 5
    "#;
    assert!(parse_and_check(invalid_let_colon_eq).is_err());
}

#[test]
fn test_manual_memory_valid_examples_typecheck() {
    let packet_code = r#"
        struct Stats {
            packets_processed: int,
        }

        fn processNetworkPacket(buffer_size: usize): Stats {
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
    "#;
    if let Err(e) = parse_and_check(packet_code) {
        panic!("packet_code failed: {}", e);
    }

    let obj_and_str_code = r#"
        struct Person {
            name: str,
            age: i32,
        }

        fn run() {
            raw {
                let people: *Person = Memory.alloc<Person>(2);
                defer Memory.free(people);

                people.name = "vishnu";
                people.age = 25;
                people[1].name = "arun";
                people[1].age = 30;

                let name: str = "vishnu";
                let msg: RawStr = String.concat("hello ", name);
                defer msg.free();
                print(msg);
            }
        }
    "#;
    if let Err(e) = parse_and_check(obj_and_str_code) {
        panic!("obj_and_str_code failed: {}", e);
    }
}

#[test]
fn test_manual_memory_safety_diagnostics() {
    // E0501: pointer indexing outside raw block
    let outside_raw = r#"
        fn bad(ptr: *i32) {
            let x: i32 = ptr[0];
        }
    "#;
    let err = parse_and_check(outside_raw).expect_err("Expected E0501");
    assert!(err.contains("E0501"));

    // E0502: nullable pointer deref before null check
    let nullable_ptr = r#"
        fn bad(ptr: ?*i32) {
            raw {
                let x: i32 = *ptr;
            }
        }
    "#;
    let err = parse_and_check(nullable_ptr).expect_err("Expected E0502");
    assert!(err.contains("E0502"));

    // Narrowed nullable pointer succeeds
    let narrowed_ptr = r#"
        fn ok(ptr: ?*i32) {
            raw {
                if (ptr != null) {
                    let x: i32 = *ptr;
                }
            }
        }
    "#;
    assert!(parse_and_check(narrowed_ptr).is_ok());

    // E0505: GC object literal inside raw
    let gc_in_raw = r#"
        raw {
            let obj = { a: 1 };
        }
    "#;
    let err = parse_and_check(gc_in_raw).expect_err("Expected E0505");
    assert!(err.contains("E0505"));

    // E0506: return address of local variable
    let escape_local = r#"
        fn bad(): *i32 {
            let x: i32 = 10;
            raw {
                return &x;
            }
        }
    "#;
    let err = parse_and_check(escape_local).expect_err("Expected E0506");
    assert!(err.contains("E0506"));

    // E0507: store raw pointer in GC array
    let ptr_in_gc_arr = r#"
        fn bad(ptr: *i32) {
            let arr = [ptr];
        }
    "#;
    let err = parse_and_check(ptr_in_gc_arr).expect_err("Expected E0507");
    assert!(err.contains("E0507"));

    // E0403: cyclic struct value containment vs self-pointer allowed
    let cyclic_value = r#"
        struct A { b: B }
        struct B { a: A }
    "#;
    let err = parse_and_check(cyclic_value).expect_err("Expected E0403");
    assert!(err.contains("E0403"));

    let self_ptr_node = r#"
        struct Node {
            val: i32,
            next: ?*Node,
        }
    "#;
    assert!(parse_and_check(self_ptr_node).is_ok());

    // E0308: const reassignment rejected
    let const_reassign = r#"
        const x: i32 = 1;
        x = 2;
    "#;
    let err = parse_and_check(const_reassign).expect_err("Expected E0308");
    assert!(err.contains("E0308"));
}

#[test]
fn test_packed_struct_layout_offsets_and_alignment() {
    use std::collections::{HashMap, HashSet};
    use crate::frontend::ast::TypeNode;
    use crate::frontend::layout::{compute_struct_layout, StructLayoutInput};

    let mut structs = HashMap::new();
    structs.insert(
        "Mixed".to_string(),
        StructLayoutInput {
            composed: vec![],
            fields: vec![
                ("tag".to_string(), TypeNode::from_type_str("u8")),     // offset 0, size 1
                ("count".to_string(), TypeNode::from_type_str("i32")),  // offset 4 (align 4), size 4
                ("ptr".to_string(), TypeNode::from_type_str("*u8")),    // offset 8 (align 8), size 8
                ("tail".to_string(), TypeNode::from_type_str("u8")),    // offset 16, size 1 -> total 24 (align 8)
            ],
        },
    );
    let mut visiting = HashSet::new();
    let layout = compute_struct_layout("Mixed", &structs, &mut visiting).unwrap();
    assert!(layout.is_unmanaged);
    assert_eq!(layout.align_bytes, 8);
    assert_eq!(layout.size_bytes, 24);
    assert_eq!(layout.fields[0].offset, 0);
    assert_eq!(layout.fields[1].offset, 4);
    assert_eq!(layout.fields[2].offset, 8);
    assert_eq!(layout.fields[3].offset, 16);
}

#[test]
fn test_erm_indexeddb_client_import_typechecking_and_server_isolation() {
    let valid_client = r#"
        import { openDB, keyRange, useIndexedDB, deleteDB } from "erm/indexeddb"

        async fn bootstrap() {
            const db = await openDB("notes-db", 1, {})
            const items = await db.getAll("notes", keyRange.lowerBound("a", false), 20)
            const state = useIndexedDB("notes-db", "prefs", "theme", "light")
            await db.close()
            await deleteDB("temp-db", {})
            return items
        }
    "#;
    if let Err(e) = parse_and_check(valid_client) {
        panic!("Valid client IndexedDB script failed typecheck: {}", e);
    }

    // Without importing erm/indexeddb, server scripts still reject undeclared browser identifiers
    let server_typo = r#"
        fn bad() {
            return indexedDB
        }
    "#;
    let err = parse_and_check(server_typo).expect_err("Expected E0201 outside client import");
    assert!(err.contains("E0201"));
}
