use std::collections::{HashMap, HashSet};
use crate::frontend::ast::{PrimitiveType, TypeNode};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TypeByteLayout {
    pub size: usize,
    pub align: usize,
    pub is_unmanaged: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FieldByteLayout {
    pub name: String,
    pub offset: usize,
    pub size: usize,
    pub align: usize,
    pub ty: TypeNode,
    pub is_unmanaged: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StructByteLayout {
    pub name: String,
    pub fields: Vec<FieldByteLayout>,
    pub size_bytes: usize,
    pub align_bytes: usize,
    pub is_unmanaged: bool,
}

#[derive(Debug, Clone)]
pub struct StructLayoutInput {
    pub composed: Vec<String>,
    pub fields: Vec<(String, TypeNode)>,
}

const PTR_SIZE: usize = 8;
const PTR_ALIGN: usize = 8;

#[inline]
pub fn align_up(value: usize, align: usize) -> usize {
    if align <= 1 {
        return value;
    }
    (value + align - 1) & !(align - 1)
}

pub fn builtin_type_layout(name: &str) -> Option<TypeByteLayout> {
    match name {
        // RawStr { ptr: *u8 (8), len: usize (8), cap: usize (8) }
        "RawStr" => Some(TypeByteLayout {
            size: 24,
            align: 8,
            is_unmanaged: true,
        }),
        // RawVec { ptr: *T (8), len: usize (8), cap: usize (8) }
        "RawVec" => Some(TypeByteLayout {
            size: 24,
            align: 8,
            is_unmanaged: true,
        }),
        // Arena { slabs_ptr: *void (8), cursor: usize (8), end: usize (8), slab_size: usize (8) }
        "Arena" => Some(TypeByteLayout {
            size: 32,
            align: 8,
            is_unmanaged: true,
        }),
        // FixedBuffer { buf_ptr: *u8 (8), len: usize (8), offset: usize (8) }
        "FixedBuffer" => Some(TypeByteLayout {
            size: 24,
            align: 8,
            is_unmanaged: true,
        }),
        _ => None,
    }
}

pub fn compute_type_layout(
    ty: &TypeNode,
    structs: &HashMap<String, StructLayoutInput>,
    visiting: &mut HashSet<String>,
) -> Result<TypeByteLayout, String> {
    match ty {
        TypeNode::Primitive(p) => Ok(match p {
            PrimitiveType::Void | PrimitiveType::Null => TypeByteLayout {
                size: 0,
                align: 1,
                is_unmanaged: true,
            },
            PrimitiveType::Bool | PrimitiveType::I8 | PrimitiveType::U8 => TypeByteLayout {
                size: 1,
                align: 1,
                is_unmanaged: true,
            },
            PrimitiveType::I16 | PrimitiveType::U16 => TypeByteLayout {
                size: 2,
                align: 2,
                is_unmanaged: true,
            },
            PrimitiveType::I32 | PrimitiveType::U32 | PrimitiveType::F32 => TypeByteLayout {
                size: 4,
                align: 4,
                is_unmanaged: true,
            },
            PrimitiveType::Int
            | PrimitiveType::I64
            | PrimitiveType::U64
            | PrimitiveType::Isize
            | PrimitiveType::Usize
            | PrimitiveType::Float
            | PrimitiveType::F64 => TypeByteLayout {
                size: 8,
                align: 8,
                is_unmanaged: true,
            },
            // Non-owning slice { ptr: *u8, len: usize }
            PrimitiveType::Str => TypeByteLayout {
                size: PTR_SIZE * 2,
                align: PTR_ALIGN,
                is_unmanaged: true,
            },
            // GC-backed or dynamic NaN-boxed Value types
            PrimitiveType::String
            | PrimitiveType::Number
            | PrimitiveType::Any
            | PrimitiveType::Unknown
            | PrimitiveType::Never => TypeByteLayout {
                size: 8,
                align: 8,
                is_unmanaged: false,
            },
        }),
        TypeNode::Pointer(_) => Ok(TypeByteLayout {
            size: PTR_SIZE,
            align: PTR_ALIGN,
            is_unmanaged: true,
        }),
        TypeNode::Nullable(inner) => {
            if matches!(inner.as_ref(), TypeNode::Pointer(_)) {
                Ok(TypeByteLayout {
                    size: PTR_SIZE,
                    align: PTR_ALIGN,
                    is_unmanaged: true,
                })
            } else {
                Ok(TypeByteLayout {
                    size: 8,
                    align: 8,
                    is_unmanaged: false,
                })
            }
        }
        TypeNode::Slice(_) => Ok(TypeByteLayout {
            size: PTR_SIZE * 2,
            align: PTR_ALIGN,
            is_unmanaged: true,
        }),
        TypeNode::FixedArray(elem, len) => {
            let elem_layout = compute_type_layout(elem, structs, visiting)?;
            let stride = align_up(elem_layout.size, elem_layout.align);
            Ok(TypeByteLayout {
                size: stride * (*len),
                align: elem_layout.align,
                is_unmanaged: elem_layout.is_unmanaged,
            })
        }
        TypeNode::Named(name, _) => {
            if let Some(builtin) = builtin_type_layout(name) {
                return Ok(builtin);
            }
            if structs.contains_key(name) {
                let s_layout = compute_struct_layout(name, structs, visiting)?;
                return Ok(TypeByteLayout {
                    size: s_layout.size_bytes,
                    align: s_layout.align_bytes,
                    is_unmanaged: s_layout.is_unmanaged,
                });
            }
            Ok(TypeByteLayout {
                size: 8,
                align: 8,
                is_unmanaged: false,
            })
        }
        TypeNode::Array(_)
        | TypeNode::Tuple(_)
        | TypeNode::Object(_)
        | TypeNode::Function { .. }
        | TypeNode::Union(_)
        | TypeNode::Intersection(_)
        | TypeNode::Literal(_) => Ok(TypeByteLayout {
            size: 8,
            align: 8,
            is_unmanaged: false,
        }),
    }
}

fn collect_flattened_fields(
    name: &str,
    structs: &HashMap<String, StructLayoutInput>,
    visiting: &mut HashSet<String>,
) -> Result<Vec<(String, TypeNode)>, String> {
    if visiting.contains(name) {
        return Err(format!("Cyclic struct value containment detected in '{}'", name));
    }
    let def = structs
        .get(name)
        .ok_or_else(|| format!("Unknown struct '{}'", name))?;

    visiting.insert(name.to_string());
    let mut all_fields: Vec<(String, TypeNode)> = Vec::new();
    for parent in &def.composed {
        if structs.contains_key(parent) {
            let parent_fields = collect_flattened_fields(parent, structs, visiting)?;
            for pf in parent_fields {
                if !all_fields.iter().any(|(n, _)| n == &pf.0) {
                    all_fields.push(pf);
                }
            }
        }
    }
    for f in &def.fields {
        if let Some(idx) = all_fields.iter().position(|(n, _)| n == &f.0) {
            all_fields[idx] = f.clone();
        } else {
            all_fields.push(f.clone());
        }
    }
    visiting.remove(name);
    Ok(all_fields)
}

pub fn compute_struct_layout(
    name: &str,
    structs: &HashMap<String, StructLayoutInput>,
    visiting: &mut HashSet<String>,
) -> Result<StructByteLayout, String> {
    if visiting.contains(name) {
        return Err(format!("Cyclic struct value containment detected in '{}'", name));
    }
    let flat_fields = collect_flattened_fields(name, structs, visiting)?;

    visiting.insert(name.to_string());
    let mut offset = 0usize;
    let mut max_align = 1usize;
    let mut is_unmanaged = true;
    let mut field_layouts = Vec::with_capacity(flat_fields.len());

    for (f_name, f_ty) in flat_fields {
        let f_layout = compute_type_layout(&f_ty, structs, visiting)?;
        let aligned = align_up(offset, f_layout.align);
        offset = aligned + f_layout.size;
        if f_layout.align > max_align {
            max_align = f_layout.align;
        }
        if !f_layout.is_unmanaged {
            is_unmanaged = false;
        }
        field_layouts.push(FieldByteLayout {
            name: f_name,
            offset: aligned,
            size: f_layout.size,
            align: f_layout.align,
            ty: f_ty,
            is_unmanaged: f_layout.is_unmanaged,
        });
    }
    visiting.remove(name);

    let total_size = align_up(offset, max_align);
    Ok(StructByteLayout {
        name: name.to_string(),
        fields: field_layouts,
        size_bytes: total_size,
        align_bytes: max_align,
        is_unmanaged,
    })
}
