use crate::gc::{
    GcData, gc_allocate, gc_vec_new, gc_write_barrier, get_or_create_string,
};
use crate::value::Value;

/// Returns the element count of an Eronom array (`0` for non-arrays).
pub fn native_array_len(args: Vec<Value>) -> Value {
    if args.is_empty() {
        return Value::number(0.0);
    }
    let arr_val = args[0];
    if !arr_val.is_array() {
        return Value::number(0.0);
    }
    let arr_ptr = arr_val.as_gc_ptr();
    unsafe {
        match &(*arr_ptr).data {
            GcData::Array(arr) => Value::number(arr.len() as f64),
            _ => Value::number(0.0),
        }
    }
}

/// Appends an element to an Eronom array in-place while upholding GC write barriers.
pub fn native_array_push(args: Vec<Value>) -> Value {
    if args.len() < 2 {
        return Value::null();
    }
    let arr_val = args[0];
    let elem = args[1];
    if !arr_val.is_array() {
        return Value::null();
    }
    let arr_ptr = arr_val.as_gc_ptr();
    unsafe {
        if let GcData::Array(arr) = &mut (*arr_ptr).data {
            gc_write_barrier(arr_ptr, &elem);
            arr.push(elem);
        }
    }
    Value::null()
}

pub fn native_string_split(args: Vec<Value>) -> Value {
    if args.len() < 2 {
        return Value::null();
    }
    let Some(s) = args[0].as_str() else {
        return Value::null();
    };
    let Some(sep) = args[1].as_str() else {
        return Value::null();
    };
    let mut parts = gc_vec_new();
    for part in s.split(sep) {
        parts.push(Value::string(get_or_create_string(part)));
    }
    let ptr = gc_allocate(GcData::Array(parts));
    Value::array(ptr)
}

pub fn native_string_includes(args: Vec<Value>) -> Value {
    if args.len() < 2 {
        return Value::boolean(false);
    }
    let Some(s) = args[0].as_str() else {
        return Value::boolean(false);
    };
    let Some(search) = args[1].as_str() else {
        return Value::boolean(false);
    };
    Value::boolean(s.contains(search))
}

pub fn native_string_starts_with(args: Vec<Value>) -> Value {
    if args.len() < 2 {
        return Value::boolean(false);
    }
    let Some(s) = args[0].as_str() else {
        return Value::boolean(false);
    };
    let Some(prefix) = args[1].as_str() else {
        return Value::boolean(false);
    };
    Value::boolean(s.starts_with(prefix))
}

pub fn native_string_ends_with(args: Vec<Value>) -> Value {
    if args.len() < 2 {
        return Value::boolean(false);
    }
    let Some(s) = args[0].as_str() else {
        return Value::boolean(false);
    };
    let Some(suffix) = args[1].as_str() else {
        return Value::boolean(false);
    };
    Value::boolean(s.ends_with(suffix))
}

pub fn native_string_substring(args: Vec<Value>) -> Value {
    if args.len() < 2 {
        return Value::null();
    }
    let Some(s) = args[0].as_str() else {
        return Value::null();
    };
    let start = args[1].as_number() as usize;
    let end = if args.len() >= 3 {
        args[2].as_number() as usize
    } else {
        s.len()
    };
    if start > s.len()
        || end > s.len()
        || start > end
        || !s.is_char_boundary(start)
        || !s.is_char_boundary(end)
    {
        return Value::null();
    }
    let sub = &s[start..end];
    let ptr = get_or_create_string(sub);
    Value::string(ptr)
}

pub fn native_string_replace(args: Vec<Value>) -> Value {
    if args.len() < 3 {
        return Value::null();
    }
    let Some(s) = args[0].as_str() else {
        return Value::null();
    };
    let Some(from) = args[1].as_str() else {
        return Value::null();
    };
    let Some(to) = args[2].as_str() else {
        return Value::null();
    };
    let replaced = s.replace(from, to);
    let ptr = get_or_create_string(&replaced);
    Value::string(ptr)
}

pub fn native_string_trim(args: Vec<Value>) -> Value {
    if args.is_empty() {
        return Value::null();
    }
    let Some(s) = args[0].as_str() else {
        return Value::null();
    };
    let trimmed = s.trim();
    let ptr = get_or_create_string(trimmed);
    Value::string(ptr)
}

pub fn native_string_length(args: Vec<Value>) -> Value {
    if args.is_empty() {
        return Value::number(0.0);
    }
    let Some(s) = args[0].as_str() else {
        return Value::number(0.0);
    };
    Value::number(s.len() as f64)
}

pub fn native_string_char_at(args: Vec<Value>) -> Value {
    if args.len() < 2 {
        return Value::null();
    }
    let Some(s) = args[0].as_str() else {
        return Value::null();
    };
    let idx = args[1].as_number() as usize;
    if let Some(c) = s.chars().nth(idx) {
        let mut buf = [0; 4];
        let c_str = c.encode_utf8(&mut buf);
        let ptr = get_or_create_string(c_str);
        Value::string(ptr)
    } else {
        Value::null()
    }
}

pub fn native_string_index_of(args: Vec<Value>) -> Value {
    if args.len() < 2 {
        return Value::number(-1.0);
    }
    let Some(s) = args[0].as_str() else {
        return Value::number(-1.0);
    };
    let Some(search) = args[1].as_str() else {
        return Value::number(-1.0);
    };
    match s.find(search) {
        Some(idx) => Value::number(idx as f64),
        None => Value::number(-1.0),
    }
}

