use std::collections::{HashMap, HashSet};
use crate::frontend::ast::{PrimitiveType, TypeNode};
use crate::frontend::layout::StructLayoutInput;

#[derive(Debug, Clone)]
pub struct TypeEnv {
    scopes: Vec<HashMap<String, TypeNode>>,
    const_scopes: Vec<HashSet<String>>,
    type_aliases: HashMap<String, (Vec<String>, TypeNode)>,
    structs: HashMap<String, Vec<(String, TypeNode)>>,
    struct_composed: HashMap<String, Vec<String>>,
    struct_methods: HashMap<String, HashMap<String, TypeNode>>,
    interfaces: HashMap<String, Vec<(String, TypeNode)>>,
    pub current_return_type: Option<TypeNode>,
}

impl Default for TypeEnv {
    fn default() -> Self {
        Self::new()
    }
}

impl TypeEnv {
    pub fn new() -> Self {
        let mut env = Self {
            scopes: vec![HashMap::new()],
            const_scopes: vec![HashSet::new()],
            type_aliases: HashMap::new(),
            structs: HashMap::new(),
            struct_composed: HashMap::new(),
            struct_methods: HashMap::new(),
            interfaces: HashMap::new(),
            current_return_type: None,
        };

        // Standard global builtins
        env.define_var("print".to_string(), TypeNode::Function {
            params: vec![TypeNode::Primitive(PrimitiveType::Any)],
            return_type: Box::new(TypeNode::Primitive(PrimitiveType::Void)),
        });

        let ptr_u8 = TypeNode::Pointer(Box::new(TypeNode::Primitive(PrimitiveType::U8)));
        let ptr_void = TypeNode::Pointer(Box::new(TypeNode::Primitive(PrimitiveType::Void)));
        let usize_ty = TypeNode::Primitive(PrimitiveType::Usize);
        let u8_ty = TypeNode::Primitive(PrimitiveType::U8);
        let str_ty = TypeNode::Primitive(PrimitiveType::Str);
        let void_ty = TypeNode::Primitive(PrimitiveType::Void);

        // Manual-memory core types & helpers
        env.define_struct(
            "RawStr".to_string(),
            vec![
                ("ptr".to_string(), ptr_u8.clone()),
                ("len".to_string(), usize_ty.clone()),
                ("cap".to_string(), usize_ty.clone()),
            ],
        );
        let mut raw_str_methods = HashMap::new();
        raw_str_methods.insert(
            "free".to_string(),
            TypeNode::Function {
                params: vec![],
                return_type: Box::new(void_ty.clone()),
            },
        );
        raw_str_methods.insert(
            "asStr".to_string(),
            TypeNode::Function {
                params: vec![],
                return_type: Box::new(str_ty.clone()),
            },
        );
        env.struct_methods.insert("RawStr".to_string(), raw_str_methods);

        let mut arena_methods = HashMap::new();
        arena_methods.insert(
            "alloc".to_string(),
            TypeNode::Function {
                params: vec![usize_ty.clone()],
                return_type: Box::new(ptr_void.clone()),
            },
        );
        arena_methods.insert(
            "reset".to_string(),
            TypeNode::Function {
                params: vec![],
                return_type: Box::new(void_ty.clone()),
            },
        );
        arena_methods.insert(
            "destroy".to_string(),
            TypeNode::Function {
                params: vec![],
                return_type: Box::new(void_ty.clone()),
            },
        );
        env.define_struct("Arena".to_string(), vec![]);
        env.struct_methods.insert("Arena".to_string(), arena_methods);
        env.define_var(
            "Arena".to_string(),
            TypeNode::Object(vec![crate::frontend::ast::PropertySignature {
                name: "new".to_string(),
                ty: TypeNode::Function {
                    params: vec![usize_ty.clone()],
                    return_type: Box::new(TypeNode::Named("Arena".to_string(), vec![])),
                },
                optional: false,
            }]),
        );

        let mut fixed_buf_methods = HashMap::new();
        fixed_buf_methods.insert(
            "alloc".to_string(),
            TypeNode::Function {
                params: vec![usize_ty.clone()],
                return_type: Box::new(TypeNode::Nullable(Box::new(ptr_void.clone()))),
            },
        );
        fixed_buf_methods.insert(
            "reset".to_string(),
            TypeNode::Function {
                params: vec![],
                return_type: Box::new(void_ty.clone()),
            },
        );
        env.define_struct(
            "FixedBuffer".to_string(),
            vec![
                ("ptr".to_string(), ptr_u8.clone()),
                ("len".to_string(), usize_ty.clone()),
                ("offset".to_string(), usize_ty.clone()),
            ],
        );
        env.struct_methods.insert("FixedBuffer".to_string(), fixed_buf_methods);
        env.define_var(
            "FixedBuffer".to_string(),
            TypeNode::Object(vec![crate::frontend::ast::PropertySignature {
                name: "init".to_string(),
                ty: TypeNode::Function {
                    params: vec![TypeNode::Slice(Box::new(u8_ty.clone()))],
                    return_type: Box::new(TypeNode::Named("FixedBuffer".to_string(), vec![])),
                },
                optional: false,
            }]),
        );

        let any_ty = TypeNode::Primitive(PrimitiveType::Any);
        let mut raw_vec_methods = HashMap::new();
        raw_vec_methods.insert(
            "push".to_string(),
            TypeNode::Function {
                params: vec![any_ty.clone()],
                return_type: Box::new(void_ty.clone()),
            },
        );
        raw_vec_methods.insert(
            "pop".to_string(),
            TypeNode::Function {
                params: vec![],
                return_type: Box::new(any_ty.clone()),
            },
        );
        raw_vec_methods.insert(
            "clear".to_string(),
            TypeNode::Function {
                params: vec![],
                return_type: Box::new(void_ty.clone()),
            },
        );
        raw_vec_methods.insert(
            "free".to_string(),
            TypeNode::Function {
                params: vec![],
                return_type: Box::new(void_ty.clone()),
            },
        );
        raw_vec_methods.insert(
            "asSlice".to_string(),
            TypeNode::Function {
                params: vec![],
                return_type: Box::new(TypeNode::Slice(Box::new(any_ty.clone()))),
            },
        );
        env.define_struct(
            "RawVec".to_string(),
            vec![
                ("ptr".to_string(), ptr_void.clone()),
                ("len".to_string(), usize_ty.clone()),
                ("cap".to_string(), usize_ty.clone()),
            ],
        );
        env.struct_methods.insert("RawVec".to_string(), raw_vec_methods);
        env.define_var(
            "RawVec".to_string(),
            TypeNode::Object(vec![
                crate::frontend::ast::PropertySignature {
                    name: "init".to_string(),
                    ty: TypeNode::Function {
                        params: vec![],
                        return_type: Box::new(TypeNode::Named("RawVec".to_string(), vec![any_ty.clone()])),
                    },
                    optional: false,
                },
                crate::frontend::ast::PropertySignature {
                    name: "withCapacity".to_string(),
                    ty: TypeNode::Function {
                        params: vec![usize_ty.clone()],
                        return_type: Box::new(TypeNode::Named("RawVec".to_string(), vec![any_ty])),
                    },
                    optional: false,
                },
            ]),
        );

        env.define_var(
            "DebugAllocator".to_string(),
            TypeNode::Object(vec![
                crate::frontend::ast::PropertySignature {
                    name: "leakCount".to_string(),
                    ty: TypeNode::Function {
                        params: vec![],
                        return_type: Box::new(usize_ty.clone()),
                    },
                    optional: false,
                },
                crate::frontend::ast::PropertySignature {
                    name: "liveBytes".to_string(),
                    ty: TypeNode::Function {
                        params: vec![],
                        return_type: Box::new(usize_ty.clone()),
                    },
                    optional: false,
                },
                crate::frontend::ast::PropertySignature {
                    name: "reset".to_string(),
                    ty: TypeNode::Function {
                        params: vec![],
                        return_type: Box::new(void_ty.clone()),
                    },
                    optional: false,
                },
            ]),
        );

        env.define_var(
            "Memory".to_string(),
            TypeNode::Object(vec![
                crate::frontend::ast::PropertySignature {
                    name: "alloc".to_string(),
                    ty: TypeNode::Function {
                        params: vec![usize_ty.clone()],
                        return_type: Box::new(ptr_void.clone()),
                    },
                    optional: false,
                },
                crate::frontend::ast::PropertySignature {
                    name: "zeroed".to_string(),
                    ty: TypeNode::Function {
                        params: vec![usize_ty.clone()],
                        return_type: Box::new(ptr_void.clone()),
                    },
                    optional: false,
                },
                crate::frontend::ast::PropertySignature {
                    name: "realloc".to_string(),
                    ty: TypeNode::Function {
                        params: vec![ptr_void.clone(), usize_ty.clone()],
                        return_type: Box::new(ptr_void.clone()),
                    },
                    optional: false,
                },
                crate::frontend::ast::PropertySignature {
                    name: "free".to_string(),
                    ty: TypeNode::Function {
                        params: vec![TypeNode::Nullable(Box::new(ptr_void.clone()))],
                        return_type: Box::new(void_ty.clone()),
                    },
                    optional: false,
                },
                crate::frontend::ast::PropertySignature {
                    name: "copy".to_string(),
                    ty: TypeNode::Function {
                        params: vec![ptr_void.clone(), ptr_void.clone(), usize_ty.clone()],
                        return_type: Box::new(void_ty.clone()),
                    },
                    optional: false,
                },
                crate::frontend::ast::PropertySignature {
                    name: "move".to_string(),
                    ty: TypeNode::Function {
                        params: vec![ptr_void.clone(), ptr_void.clone(), usize_ty.clone()],
                        return_type: Box::new(void_ty.clone()),
                    },
                    optional: false,
                },
                crate::frontend::ast::PropertySignature {
                    name: "set".to_string(),
                    ty: TypeNode::Function {
                        params: vec![ptr_void, u8_ty, usize_ty],
                        return_type: Box::new(void_ty),
                    },
                    optional: false,
                },
            ]),
        );

        env.define_var(
            "String".to_string(),
            TypeNode::Object(vec![
                crate::frontend::ast::PropertySignature {
                    name: "concat".to_string(),
                    ty: TypeNode::Function {
                        params: vec![str_ty.clone(), str_ty.clone()],
                        return_type: Box::new(TypeNode::Named("RawStr".to_string(), vec![])),
                    },
                    optional: false,
                },
                crate::frontend::ast::PropertySignature {
                    name: "fromSlice".to_string(),
                    ty: TypeNode::Function {
                        params: vec![TypeNode::Union(vec![
                            str_ty,
                            TypeNode::Slice(Box::new(TypeNode::Primitive(PrimitiveType::U8))),
                        ])],
                        return_type: Box::new(TypeNode::Named("RawStr".to_string(), vec![])),
                    },
                    optional: false,
                },
            ]),
        );

        let any_ty = TypeNode::Primitive(PrimitiveType::Any);
        let num_ty = TypeNode::Primitive(PrimitiveType::Number);
        let bool_ty = TypeNode::Primitive(PrimitiveType::Bool);
        let str_ty = TypeNode::Primitive(PrimitiveType::String);
        let byte_array_ty = TypeNode::Array(Box::new(num_ty.clone()));
        let compress_fn_ty = TypeNode::Function {
            params: vec![any_ty.clone(), num_ty.clone()],
            return_type: Box::new(TypeNode::Nullable(Box::new(byte_array_ty.clone()))),
        };
        for name in [
            "Eronom_nativeGzipCompress",
            "Eronom_nativeGzipDecompress",
            "Eronom_nativeDeflateCompress",
            "Eronom_nativeDeflateDecompress",
            "Eronom_nativeZlibCompress",
            "Eronom_nativeZlibDecompress",
            "Eronom_nativeBrotliCompress",
            "Eronom_nativeBrotliDecompress",
            "Eronom_nativeZstdCompress",
            "Eronom_nativeZstdDecompress",
            "Eronom_nativeZstdTrainDict",
        ] {
            env.define_var(name.to_string(), compress_fn_ty.clone());
        }

        let decompress_text_ty = TypeNode::Function {
            params: vec![any_ty.clone(), num_ty.clone()],
            return_type: Box::new(TypeNode::Nullable(Box::new(str_ty.clone()))),
        };
        for name in [
            "Eronom_nativeGzipDecompressText",
            "Eronom_nativeDeflateDecompressText",
            "Eronom_nativeZlibDecompressText",
            "Eronom_nativeBrotliDecompressText",
            "Eronom_nativeZstdDecompressText",
        ] {
            env.define_var(name.to_string(), decompress_text_ty.clone());
        }

        let dict_bytes_ty = TypeNode::Function {
            params: vec![any_ty.clone(), any_ty.clone(), num_ty.clone()],
            return_type: Box::new(TypeNode::Nullable(Box::new(byte_array_ty.clone()))),
        };
        for name in [
            "Eronom_nativeZlibCompressWithDict",
            "Eronom_nativeZlibDecompressWithDict",
            "Eronom_nativeDeflateCompressWithDict",
            "Eronom_nativeDeflateDecompressWithDict",
            "Eronom_nativeZstdCompressWithDict",
            "Eronom_nativeZstdDecompressWithDict",
        ] {
            env.define_var(name.to_string(), dict_bytes_ty.clone());
        }

        let dict_text_ty = TypeNode::Function {
            params: vec![any_ty.clone(), any_ty.clone(), num_ty.clone()],
            return_type: Box::new(TypeNode::Nullable(Box::new(str_ty.clone()))),
        };
        for name in [
            "Eronom_nativeZlibDecompressTextWithDict",
            "Eronom_nativeDeflateDecompressTextWithDict",
            "Eronom_nativeZstdDecompressTextWithDict",
        ] {
            env.define_var(name.to_string(), dict_text_ty.clone());
        }

        env.define_var(
            "Eronom_nativeZlibVersion".to_string(),
            TypeNode::Function {
                params: vec![],
                return_type: Box::new(str_ty.clone()),
            },
        );
        env.define_var(
            "Eronom_nativeZstdVersion".to_string(),
            TypeNode::Function {
                params: vec![],
                return_type: Box::new(str_ty.clone()),
            },
        );
        env.define_var(
            "Eronom_nativeStreamCreate".to_string(),
            TypeNode::Function {
                params: vec![any_ty.clone(), any_ty.clone(), any_ty.clone()],
                return_type: Box::new(TypeNode::Nullable(Box::new(num_ty.clone()))),
            },
        );
        env.define_var(
            "Eronom_nativeStreamPush".to_string(),
            TypeNode::Function {
                params: vec![any_ty.clone(), any_ty.clone(), any_ty.clone()],
                return_type: Box::new(TypeNode::Nullable(Box::new(byte_array_ty.clone()))),
            },
        );
        env.define_var(
            "Eronom_nativeStreamPushText".to_string(),
            TypeNode::Function {
                params: vec![any_ty.clone(), any_ty.clone()],
                return_type: Box::new(TypeNode::Nullable(Box::new(str_ty.clone()))),
            },
        );
        env.define_var(
            "Eronom_nativeStreamFinish".to_string(),
            TypeNode::Function {
                params: vec![any_ty.clone()],
                return_type: Box::new(TypeNode::Nullable(Box::new(byte_array_ty))),
            },
        );
        env.define_var(
            "Eronom_nativeStreamFinishText".to_string(),
            TypeNode::Function {
                params: vec![any_ty.clone()],
                return_type: Box::new(TypeNode::Nullable(Box::new(str_ty))),
            },
        );
        env.define_var(
            "Eronom_nativeStreamReset".to_string(),
            TypeNode::Function {
                params: vec![any_ty.clone(), any_ty.clone()],
                return_type: Box::new(bool_ty.clone()),
            },
        );
        env.define_var(
            "Eronom_nativeStreamClose".to_string(),
            TypeNode::Function {
                params: vec![any_ty.clone()],
                return_type: Box::new(bool_ty.clone()),
            },
        );
        env.define_var(
            "Eronom_nativeStreamSetHeader".to_string(),
            TypeNode::Function {
                params: vec![
                    any_ty.clone(),
                    any_ty.clone(),
                    any_ty.clone(),
                    any_ty.clone(),
                    any_ty.clone(),
                ],
                return_type: Box::new(bool_ty),
            },
        );
        env.define_var(
            "Eronom_nativeStreamGetHeader".to_string(),
            TypeNode::Function {
                params: vec![any_ty.clone()],
                return_type: Box::new(any_ty.clone()),
            },
        );

        let checksum_fn_ty = TypeNode::Function {
            params: vec![any_ty, num_ty.clone()],
            return_type: Box::new(num_ty),
        };
        for name in ["Eronom_nativeCrc32", "Eronom_nativeAdler32"] {
            env.define_var(name.to_string(), checksum_fn_ty.clone());
        }

        env
    }

    pub fn register_erm_indexeddb_types(&mut self, imported_names: &[String]) {
        let any_ty = TypeNode::Primitive(PrimitiveType::Any);
        let bool_ty = TypeNode::Primitive(PrimitiveType::Bool);
        let num_ty = TypeNode::Primitive(PrimitiveType::Number);
        let str_ty = TypeNode::Primitive(PrimitiveType::String);
        let void_ty = TypeNode::Primitive(PrimitiveType::Void);
        let str_arr_ty = TypeNode::Array(Box::new(str_ty.clone()));
        let any_arr_ty = TypeNode::Array(Box::new(any_ty.clone()));

        let key_range_ty = TypeNode::Named("ErmKeyRange".to_string(), vec![]);
        let index_ty = TypeNode::Named("ErmIndex".to_string(), vec![]);
        let store_ty = TypeNode::Named("ErmObjectStore".to_string(), vec![]);
        let tx_ty = TypeNode::Named("ErmTransaction".to_string(), vec![]);
        let db_ty = TypeNode::Named("ErmDatabase".to_string(), vec![]);

        let key_range_obj = TypeNode::Object(vec![
            crate::frontend::ast::PropertySignature {
                name: "only".to_string(),
                ty: TypeNode::Function {
                    params: vec![any_ty.clone()],
                    return_type: Box::new(key_range_ty.clone()),
                },
                optional: false,
            },
            crate::frontend::ast::PropertySignature {
                name: "lowerBound".to_string(),
                ty: TypeNode::Function {
                    params: vec![any_ty.clone(), bool_ty.clone()],
                    return_type: Box::new(key_range_ty.clone()),
                },
                optional: false,
            },
            crate::frontend::ast::PropertySignature {
                name: "upperBound".to_string(),
                ty: TypeNode::Function {
                    params: vec![any_ty.clone(), bool_ty.clone()],
                    return_type: Box::new(key_range_ty.clone()),
                },
                optional: false,
            },
            crate::frontend::ast::PropertySignature {
                name: "bound".to_string(),
                ty: TypeNode::Function {
                    params: vec![any_ty.clone(), any_ty.clone(), bool_ty.clone(), bool_ty.clone()],
                    return_type: Box::new(key_range_ty.clone()),
                },
                optional: false,
            },
        ]);

        self.define_struct(
            "ErmKeyRange".to_string(),
            vec![
                ("lower".to_string(), any_ty.clone()),
                ("upper".to_string(), any_ty.clone()),
                ("lowerOpen".to_string(), bool_ty.clone()),
                ("upperOpen".to_string(), bool_ty.clone()),
            ],
        );

        self.define_struct(
            "ErmIndex".to_string(),
            vec![
                ("raw".to_string(), any_ty.clone()),
                ("name".to_string(), str_ty.clone()),
                ("keyPath".to_string(), any_ty.clone()),
                ("unique".to_string(), bool_ty.clone()),
                ("multiEntry".to_string(), bool_ty.clone()),
            ],
        );
        for (m, ret) in [
            ("get", any_ty.clone()),
            ("getKey", any_ty.clone()),
            ("getAll", any_arr_ty.clone()),
            ("getAllKeys", any_arr_ty.clone()),
            ("count", num_ty.clone()),
            ("iterate", any_arr_ty.clone()),
        ] {
            self.define_struct_method(
                "ErmIndex",
                m.to_string(),
                TypeNode::Function {
                    params: vec![any_ty.clone(), num_ty.clone()],
                    return_type: Box::new(ret),
                },
            );
        }

        self.define_struct(
            "ErmObjectStore".to_string(),
            vec![
                ("raw".to_string(), any_ty.clone()),
                ("name".to_string(), str_ty.clone()),
                ("keyPath".to_string(), any_ty.clone()),
                ("autoIncrement".to_string(), bool_ty.clone()),
                ("indexNames".to_string(), str_arr_ty.clone()),
            ],
        );
        for (m, params, ret) in [
            ("ensureIndex", vec![str_ty.clone(), any_ty.clone(), any_ty.clone()], index_ty.clone()),
            ("deleteIndex", vec![str_ty.clone()], void_ty.clone()),
            ("index", vec![str_ty.clone()], index_ty.clone()),
            ("get", vec![any_ty.clone()], any_ty.clone()),
            ("getKey", vec![any_ty.clone()], any_ty.clone()),
            ("getAll", vec![any_ty.clone(), num_ty.clone()], any_arr_ty.clone()),
            ("getAllKeys", vec![any_ty.clone(), num_ty.clone()], any_arr_ty.clone()),
            ("count", vec![any_ty.clone()], num_ty.clone()),
            ("put", vec![any_ty.clone(), any_ty.clone()], any_ty.clone()),
            ("add", vec![any_ty.clone(), any_ty.clone()], any_ty.clone()),
            ("delete", vec![any_ty.clone()], void_ty.clone()),
            ("clear", vec![], void_ty.clone()),
            ("iterate", vec![any_ty.clone()], any_arr_ty.clone()),
        ] {
            self.define_struct_method(
                "ErmObjectStore",
                m.to_string(),
                TypeNode::Function {
                    params,
                    return_type: Box::new(ret),
                },
            );
        }

        self.define_struct(
            "ErmTransaction".to_string(),
            vec![
                ("raw".to_string(), any_ty.clone()),
                ("db".to_string(), db_ty.clone()),
                ("mode".to_string(), str_ty.clone()),
                ("objectStoreNames".to_string(), str_arr_ty.clone()),
                ("done".to_string(), any_ty.clone()),
            ],
        );
        self.define_struct_method(
            "ErmTransaction",
            "store".to_string(),
            TypeNode::Function {
                params: vec![str_ty.clone()],
                return_type: Box::new(store_ty.clone()),
            },
        );
        self.define_struct_method(
            "ErmTransaction",
            "abort".to_string(),
            TypeNode::Function {
                params: vec![],
                return_type: Box::new(void_ty.clone()),
            },
        );

        self.define_struct(
            "ErmDatabase".to_string(),
            vec![
                ("raw".to_string(), any_ty.clone()),
                ("name".to_string(), str_ty.clone()),
                ("version".to_string(), num_ty.clone()),
                ("isClosed".to_string(), bool_ty.clone()),
                ("objectStoreNames".to_string(), str_arr_ty),
            ],
        );
        for (m, params, ret) in [
            ("close", vec![], void_ty.clone()),
            ("ensureStore", vec![str_ty.clone(), any_ty.clone()], store_ty),
            ("deleteStore", vec![str_ty.clone()], void_ty.clone()),
            ("transaction", vec![any_ty.clone(), str_ty.clone(), any_ty.clone()], any_ty.clone()),
            ("get", vec![str_ty.clone(), any_ty.clone()], any_ty.clone()),
            ("getKey", vec![str_ty.clone(), any_ty.clone()], any_ty.clone()),
            ("getAll", vec![str_ty.clone(), any_ty.clone(), num_ty.clone()], any_arr_ty.clone()),
            ("getAllKeys", vec![str_ty.clone(), any_ty.clone(), num_ty.clone()], any_arr_ty.clone()),
            ("count", vec![str_ty.clone(), any_ty.clone()], num_ty.clone()),
            ("put", vec![str_ty.clone(), any_ty.clone(), any_ty.clone()], any_ty.clone()),
            ("add", vec![str_ty.clone(), any_ty.clone(), any_ty.clone()], any_ty.clone()),
            ("putMany", vec![str_ty.clone(), any_arr_ty.clone(), any_arr_ty.clone()], any_arr_ty.clone()),
            ("delete", vec![str_ty.clone(), any_ty.clone()], void_ty.clone()),
            ("deleteMany", vec![str_ty.clone(), any_arr_ty.clone()], void_ty.clone()),
            ("clear", vec![str_ty.clone()], void_ty.clone()),
            ("getFromIndex", vec![str_ty.clone(), str_ty.clone(), any_ty.clone()], any_ty.clone()),
            ("getAllFromIndex", vec![str_ty.clone(), str_ty.clone(), any_ty.clone(), num_ty.clone()], any_arr_ty.clone()),
            ("keysFromIndex", vec![str_ty.clone(), str_ty.clone(), any_ty.clone(), num_ty.clone()], any_arr_ty.clone()),
            ("countFromIndex", vec![str_ty.clone(), str_ty.clone(), any_ty.clone()], num_ty.clone()),
            ("iterate", vec![str_ty.clone(), any_ty.clone()], any_arr_ty.clone()),
            ("iterateIndex", vec![str_ty.clone(), str_ty.clone(), any_ty.clone()], any_arr_ty.clone()),
        ] {
            self.define_struct_method(
                "ErmDatabase",
                m.to_string(),
                TypeNode::Function {
                    params,
                    return_type: Box::new(ret),
                },
            );
        }
        let _ = tx_ty;

        let is_supported_ty = TypeNode::Function {
            params: vec![],
            return_type: Box::new(bool_ty),
        };
        let open_db_ty = TypeNode::Function {
            params: vec![str_ty.clone(), num_ty, any_ty.clone()],
            return_type: Box::new(db_ty),
        };
        let delete_db_ty = TypeNode::Function {
            params: vec![str_ty.clone(), any_ty.clone()],
            return_type: Box::new(void_ty),
        };
        let list_dbs_ty = TypeNode::Function {
            params: vec![],
            return_type: Box::new(any_arr_ty.clone()),
        };
        let use_idb_ty = TypeNode::Function {
            params: vec![any_ty.clone(), str_ty.clone(), any_ty.clone(), any_ty.clone(), any_ty.clone()],
            return_type: Box::new(any_ty.clone()),
        };
        let use_query_ty = TypeNode::Function {
            params: vec![any_ty.clone(), str_ty, any_ty.clone()],
            return_type: Box::new(any_arr_ty),
        };
        let create_store_ty = TypeNode::Function {
            params: vec![any_ty.clone()],
            return_type: Box::new(any_ty.clone()),
        };

        let idb_namespace_ty = TypeNode::Object(vec![
            crate::frontend::ast::PropertySignature { name: "isIndexedDBSupported".to_string(), ty: is_supported_ty.clone(), optional: false },
            crate::frontend::ast::PropertySignature { name: "keyRange".to_string(), ty: key_range_obj.clone(), optional: false },
            crate::frontend::ast::PropertySignature { name: "openDB".to_string(), ty: open_db_ty.clone(), optional: false },
            crate::frontend::ast::PropertySignature { name: "deleteDB".to_string(), ty: delete_db_ty.clone(), optional: false },
            crate::frontend::ast::PropertySignature { name: "listDatabases".to_string(), ty: list_dbs_ty.clone(), optional: false },
            crate::frontend::ast::PropertySignature { name: "useIndexedDB".to_string(), ty: use_idb_ty.clone(), optional: false },
            crate::frontend::ast::PropertySignature { name: "useIndexedDBQuery".to_string(), ty: use_query_ty.clone(), optional: false },
            crate::frontend::ast::PropertySignature { name: "createIndexedDBStore".to_string(), ty: create_store_ty.clone(), optional: false },
        ]);

        // Expose browser globals in client scripts importing erm/indexeddb
        self.define_var("indexedDB".to_string(), any_ty);
        self.define_var("IDBKeyRange".to_string(), key_range_obj.clone());

        for name in imported_names {
            let ty = match name.as_str() {
                "isIndexedDBSupported" => is_supported_ty.clone(),
                "keyRange" => key_range_obj.clone(),
                "openDB" => open_db_ty.clone(),
                "deleteDB" => delete_db_ty.clone(),
                "listDatabases" => list_dbs_ty.clone(),
                "useIndexedDB" => use_idb_ty.clone(),
                "useIndexedDBQuery" => use_query_ty.clone(),
                "createIndexedDBStore" => create_store_ty.clone(),
                "idb" => idb_namespace_ty.clone(),
                _ => continue,
            };
            self.define_var(name.clone(), ty);
        }
    }

    pub fn push_scope(&mut self) {
        self.scopes.push(HashMap::new());
        self.const_scopes.push(HashSet::new());
    }

    pub fn pop_scope(&mut self) {
        if self.scopes.len() > 1 {
            self.scopes.pop();
            self.const_scopes.pop();
        }
    }

    pub fn define_var(&mut self, name: String, ty: TypeNode) {
        self.define_var_with_const(name, ty, false);
    }

    pub fn define_var_with_const(&mut self, name: String, ty: TypeNode, is_const: bool) {
        if let Some(scope) = self.scopes.last_mut() {
            scope.insert(name.clone(), ty);
        }
        if let Some(consts) = self.const_scopes.last_mut() {
            if is_const {
                consts.insert(name);
            } else {
                consts.remove(&name);
            }
        }
    }

    pub fn is_const_var(&self, name: &str) -> bool {
        for idx in (0..self.scopes.len()).rev() {
            if self.scopes[idx].contains_key(name) {
                return self.const_scopes[idx].contains(name);
            }
        }
        false
    }

    pub fn set_var(&mut self, name: &str, ty: TypeNode) -> bool {
        for scope in self.scopes.iter_mut().rev() {
            if scope.contains_key(name) {
                scope.insert(name.to_string(), ty);
                return true;
            }
        }
        false
    }

    pub fn get_var(&self, name: &str) -> Option<&TypeNode> {
        for scope in self.scopes.iter().rev() {
            if let Some(ty) = scope.get(name) {
                return Some(ty);
            }
        }
        None
    }

    pub fn is_local_var(&self, name: &str) -> bool {
        for idx in (1..self.scopes.len()).rev() {
            if self.scopes[idx].contains_key(name) {
                return true;
            }
        }
        false
    }

    pub fn define_type_alias(&mut self, name: String, params: Vec<String>, ty: TypeNode) {
        self.type_aliases.insert(name, (params, ty));
    }

    pub fn define_struct(&mut self, name: String, fields: Vec<(String, TypeNode)>) {
        self.define_struct_with_composed(name, Vec::new(), fields);
    }

    pub fn define_struct_with_composed(
        &mut self,
        name: String,
        composed: Vec<String>,
        fields: Vec<(String, TypeNode)>,
    ) {
        self.struct_composed.insert(name.clone(), composed);
        self.structs.insert(name, fields);
    }

    pub fn define_struct_method(&mut self, struct_name: &str, method_name: String, fn_ty: TypeNode) {
        self.struct_methods
            .entry(struct_name.to_string())
            .or_default()
            .insert(method_name, fn_ty);
    }

    pub fn get_struct_method(&self, struct_name: &str, method_name: &str) -> Option<&TypeNode> {
        if let Some(m) = self.struct_methods.get(struct_name).and_then(|map| map.get(method_name)) {
            return Some(m);
        }
        if let Some(parents) = self.struct_composed.get(struct_name) {
            for p in parents {
                if let Some(m) = self.get_struct_method(p, method_name) {
                    return Some(m);
                }
            }
        }
        None
    }

    pub fn get_struct(&self, name: &str) -> Option<&Vec<(String, TypeNode)>> {
        self.structs.get(name)
    }

    pub fn get_flattened_struct_fields(&self, name: &str) -> Option<Vec<(String, TypeNode)>> {
        let mut visited = HashSet::new();
        self.collect_flattened_fields(name, &mut visited)
    }

    fn collect_flattened_fields(
        &self,
        name: &str,
        visited: &mut HashSet<String>,
    ) -> Option<Vec<(String, TypeNode)>> {
        if !visited.insert(name.to_string()) {
            return None;
        }
        let own = self.structs.get(name)?;
        let mut out: Vec<(String, TypeNode)> = Vec::new();
        if let Some(parents) = self.struct_composed.get(name) {
            for parent in parents {
                if let Some(parent_fields) = self.collect_flattened_fields(parent, visited) {
                    for pf in parent_fields {
                        if !out.iter().any(|(n, _)| n == &pf.0) {
                            out.push(pf);
                        }
                    }
                }
            }
        }
        for f in own {
            if let Some(idx) = out.iter().position(|(n, _)| n == &f.0) {
                out[idx] = f.clone();
            } else {
                out.push(f.clone());
            }
        }
        visited.remove(name);
        Some(out)
    }

    pub fn struct_names(&self) -> Vec<String> {
        self.structs.keys().cloned().collect()
    }

    pub fn to_layout_inputs(&self) -> HashMap<String, StructLayoutInput> {
        self.structs
            .iter()
            .map(|(name, fields)| {
                let composed = self.struct_composed.get(name).cloned().unwrap_or_default();
                let resolved_fields = fields
                    .iter()
                    .map(|(fn_name, fty)| (fn_name.clone(), self.resolve_type(fty)))
                    .collect();
                (
                    name.clone(),
                    StructLayoutInput {
                        composed,
                        fields: resolved_fields,
                    },
                )
            })
            .collect()
    }

    pub fn define_interface(&mut self, name: String, fields: Vec<(String, TypeNode)>) {
        self.interfaces.insert(name, fields);
    }

    pub fn get_interface(&self, name: &str) -> Option<&Vec<(String, TypeNode)>> {
        self.interfaces.get(name)
    }

    pub fn resolve_type(&self, ty: &TypeNode) -> TypeNode {
        match ty {
            TypeNode::Named(name, args) => {
                if let Some((params, target)) = self.type_aliases.get(name) {
                    let mut substituted = target.clone();
                    if !params.is_empty() && params.len() == args.len() {
                        let subst_map: HashMap<&str, &TypeNode> =
                            params.iter().map(|p| p.as_str()).zip(args.iter()).collect();
                        substituted = substitute_type(&substituted, &subst_map);
                    }
                    return self.resolve_type(&substituted);
                }
                ty.clone()
            }
            TypeNode::Nullable(inner) => {
                let resolved_inner = self.resolve_type(inner);
                TypeNode::Union(vec![resolved_inner, TypeNode::Primitive(PrimitiveType::Null)])
            }
            TypeNode::Array(elem) => TypeNode::Array(Box::new(self.resolve_type(elem))),
            TypeNode::Pointer(elem) => TypeNode::Pointer(Box::new(self.resolve_type(elem))),
            TypeNode::Slice(elem) => TypeNode::Slice(Box::new(self.resolve_type(elem))),
            TypeNode::FixedArray(elem, len) => {
                TypeNode::FixedArray(Box::new(self.resolve_type(elem)), *len)
            }
            TypeNode::Union(members) => {
                TypeNode::Union(members.iter().map(|m| self.resolve_type(m)).collect())
            }
            TypeNode::Intersection(members) => {
                TypeNode::Intersection(members.iter().map(|m| self.resolve_type(m)).collect())
            }
            _ => ty.clone(),
        }
    }
}

fn substitute_type(ty: &TypeNode, subst: &HashMap<&str, &TypeNode>) -> TypeNode {
    match ty {
        TypeNode::Named(name, args) => {
            if let Some(&replacement) = subst.get(name.as_str()) {
                return replacement.clone();
            }
            TypeNode::Named(
                name.clone(),
                args.iter().map(|a| substitute_type(a, subst)).collect(),
            )
        }
        TypeNode::Array(elem) => TypeNode::Array(Box::new(substitute_type(elem, subst))),
        TypeNode::Pointer(elem) => TypeNode::Pointer(Box::new(substitute_type(elem, subst))),
        TypeNode::Slice(elem) => TypeNode::Slice(Box::new(substitute_type(elem, subst))),
        TypeNode::FixedArray(elem, len) => {
            TypeNode::FixedArray(Box::new(substitute_type(elem, subst)), *len)
        }
        TypeNode::Tuple(elems) => {
            TypeNode::Tuple(elems.iter().map(|e| substitute_type(e, subst)).collect())
        }
        TypeNode::Union(members) => {
            TypeNode::Union(members.iter().map(|m| substitute_type(m, subst)).collect())
        }
        TypeNode::Intersection(members) => {
            TypeNode::Intersection(members.iter().map(|m| substitute_type(m, subst)).collect())
        }
        TypeNode::Nullable(inner) => TypeNode::Nullable(Box::new(substitute_type(inner, subst))),
        _ => ty.clone(),
    }
}
