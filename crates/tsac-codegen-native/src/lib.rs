//! tsac-codegen-native: IR → native machine code via Cranelift JIT.
//!
//! This backend compiles IR functions to native code using Cranelift's JIT
//! infrastructure. Values are represented as tagged i64 (NaN-boxing):
//!   - f64 values stored directly as their IEEE 754 bits
//!   - Null = 0x7FF8_0000_0000_0001 (a quiet NaN with tag)
//!   - Bool true = 0x7FF8_0000_0000_0002, false = 0x7FF8_0000_0000_0003
//!   - String/Object/Array = pointer with NaN tag in upper bits

use anyhow::{anyhow, Result};
use cranelift_codegen::ir::condcodes::{FloatCC, IntCC};
use cranelift_codegen::ir::types;
use cranelift_codegen::ir::{AbiParam, InstBuilder, MemFlags, Value as CLValue};
use cranelift_codegen::settings::{self, Configurable};
use cranelift_codegen::Context;
use cranelift_frontend::{FunctionBuilder, FunctionBuilderContext, Variable};
use cranelift_jit::{JITBuilder, JITModule};
use cranelift_module::{default_libcall_names, FuncId, Linkage, Module};
use std::rc::Rc;
use std::sync::Mutex;
use tsac_ir::{IRFunction, IRInst, IRModule, Reg};
use tsac_runtime::Value;

// ═══════════════════════════════════════════════════════════════════════════
// NaN-boxing constants
// ═══════════════════════════════════════════════════════════════════════════

const TAG_NULL: u64 = 0x7FF8_0000_0000_0001;
const TAG_UNDEFINED: u64 = 0x7FF8_0000_0000_0002;
const TAG_TRUE: u64 = 0x7FF8_0000_0000_0003;
const TAG_FALSE: u64 = 0x7FF8_0000_0000_0004;
const TAG_TYPE_MASK: u64 = 0xFFFF_0000_0000_0000;
const TAG_STRING: u64 = 0x7FFA_0000_0000_0000;
const TAG_OBJECT: u64 = 0x7FFB_0000_0000_0000;
const TAG_ARRAY: u64 = 0x7FFC_0000_0000_0000;
const TAG_CLOSURE: u64 = 0x7FFD_0000_0000_0000;
const TAG_PROMISE: u64 = 0x7FFE_0000_0000_0000;
const TAG_REGEX: u64 = 0x7FF9_0000_0000_0000;
const TAG_MAP: u64 = 0x7FF1_0000_0000_0000;
const TAG_SET: u64 = 0x7FF2_0000_0000_0000;
const TAG_DATE: u64 = 0x7FF3_0000_0000_0000;
const PTR_MASK: u64 = 0x0000_FFFF_FFFF_FFFF;

// ═══════════════════════════════════════════════════════════════════════════
// Helper: convert Reg(u32) to usize index
// ═══════════════════════════════════════════════════════════════════════════

#[inline]
fn r(reg: &tsac_ir::Reg) -> usize {
    reg.0 as usize
}

// ═══════════════════════════════════════════════════════════════════════════
// Runtime helpers (extern "C" functions callable from JIT'd code)
// ═══════════════════════════════════════════════════════════════════════════

/// Print a NaN-boxed value to stdout
extern "C" fn rt_print(val: u64) {
    let v = unbox_value(val);
    print!("{}", format_value(&v));
}

/// Multi-arg console.log: takes arg count + up to 8 args as u64
extern "C" fn rt_console_log(
    argc: u64,
    a0: u64,
    a1: u64,
    a2: u64,
    a3: u64,
    a4: u64,
    a5: u64,
    a6: u64,
) {
    let args = [a0, a1, a2, a3, a4, a5, a6];
    let n = argc as usize;
    let parts: Vec<String> = args[..n.min(7)]
        .iter()
        .map(|a| format_value(&unbox_value(*a)))
        .collect();
    println!("{}", parts.join(" "));
}

/// Concatenate two NaN-boxed strings, return new NaN-boxed string
extern "C" fn rt_str_concat(a: u64, b: u64) -> u64 {
    let va = unbox_value(a);
    let vb = unbox_value(b);
    let sa = match &va {
        Value::Str(s) => (**s).clone(),
        other => format_value(other),
    };
    let sb = match &vb {
        Value::Str(s) => (**s).clone(),
        other => format_value(other),
    };
    let result = format!("{}{}", sa, sb);
    box_string(result)
}

/// typeof operator: returns NaN-boxed type string
extern "C" fn rt_typeof(val: u64) -> u64 {
    let type_str = if val == TAG_UNDEFINED {
        "undefined"
    } else if val == TAG_NULL {
        "object" // typeof null === "object" in JS
    } else if val == TAG_TRUE || val == TAG_FALSE {
        "boolean"
    } else if (val & TAG_TYPE_MASK) == TAG_STRING {
        "string"
    } else if (val & TAG_TYPE_MASK) == TAG_OBJECT || (val & TAG_TYPE_MASK) == TAG_ARRAY {
        "object"
    } else if (val & TAG_TYPE_MASK) == TAG_CLOSURE {
        "function"
    } else if (val & TAG_TYPE_MASK) == TAG_REGEX {
        "object" // typeof /regex/ === "object" in JS
    } else if (val & TAG_TYPE_MASK) == TAG_MAP
        || (val & TAG_TYPE_MASK) == TAG_SET
        || (val & TAG_TYPE_MASK) == TAG_DATE
    {
        "object"
    } else {
        "number"
    };
    box_string(type_str.to_string())
}

// ═══════════════════════════════════════════════════════════════════════════
// Object/Array runtime helpers
// ═══════════════════════════════════════════════════════════════════════════

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

/// Global allocation counters for memory leak detection
static ALLOC_COUNT: AtomicUsize = AtomicUsize::new(0);
static FREE_COUNT: AtomicUsize = AtomicUsize::new(0);

// ─── ARC-managed heap types ────────────────────────────────────────────────

/// Refcounted heap object: HashMap<String, u64>
#[repr(C)]
struct RcObject {
    rc: u32,
    data: RefCell<HashMap<String, u64>>,
}

/// Refcounted heap array: Vec<u64>
#[repr(C)]
struct RcArray {
    rc: u32,
    data: RefCell<Vec<u64>>,
}

/// Refcounted heap string
#[repr(C)]
struct RcString {
    rc: u32,
    data: String,
}

// Deref impls so existing code can transparently access inner data
impl std::ops::Deref for RcObject {
    type Target = RefCell<HashMap<String, u64>>;
    fn deref(&self) -> &Self::Target {
        &self.data
    }
}

impl std::ops::DerefMut for RcObject {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.data
    }
}

impl std::ops::Deref for RcArray {
    type Target = RefCell<Vec<u64>>;
    fn deref(&self) -> &Self::Target {
        &self.data
    }
}

impl std::ops::DerefMut for RcArray {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.data
    }
}

impl std::ops::Deref for RcString {
    type Target = String;
    fn deref(&self) -> &Self::Target {
        &self.data
    }
}

impl Clone for RcString {
    fn clone(&self) -> Self {
        RcString {
            rc: 1,
            data: self.data.clone(),
        }
    }
}

impl std::fmt::Display for RcString {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.data.fmt(f)
    }
}

// Keep type aliases for backward compat in cast patterns
type HeapObject = RcObject;
type HeapArray = RcArray;

// ─── ARC retain / release ──────────────────────────────────────────────────

/// Increment refcount of a NaN-boxed heap value. No-op for non-heap values.
extern "C" fn rt_retain(val: u64) -> u64 {
    let tag = val & TAG_TYPE_MASK;
    match tag {
        t if t == TAG_STRING
            || t == TAG_OBJECT
            || t == TAG_ARRAY
            || t == TAG_CLOSURE
            || t == TAG_PROMISE =>
        {
            let ptr = (val & PTR_MASK) as *mut u32; // rc is first field in all Rc* structs
            if !ptr.is_null() {
                unsafe {
                    *ptr += 1;
                }
            }
        }
        _ => {} // numbers, booleans, null, undefined — no-op
    }
    val
}

/// Decrement refcount. When it reaches 0, free the heap object.
extern "C" fn rt_release(val: u64) {
    let tag = val & TAG_TYPE_MASK;
    match tag {
        t if t == TAG_STRING
            || t == TAG_OBJECT
            || t == TAG_ARRAY
            || t == TAG_CLOSURE
            || t == TAG_PROMISE =>
        {
            let ptr = (val & PTR_MASK) as *mut u32;
            if !ptr.is_null() {
                unsafe {
                    if *ptr > 0 {
                        *ptr -= 1;
                        if *ptr == 0 {
                            free_heap_value(val);
                        }
                    }
                }
            }
        }
        _ => {}
    }
}

/// Free a heap-allocated value and recursively release its children.
unsafe fn free_heap_value(val: u64) {
    let tag = val & TAG_TYPE_MASK;
    let raw = (val & PTR_MASK) as *mut u8;
    match tag {
        t if t == TAG_OBJECT => {
            let obj = Box::from_raw(raw as *mut RcObject);
            // Release all values stored in the object
            for v in obj.borrow().values() {
                rt_release(*v);
            }
            drop(obj);
        }
        t if t == TAG_ARRAY => {
            let arr = Box::from_raw(raw as *mut RcArray);
            // Release all elements
            for v in arr.borrow().iter() {
                rt_release(*v);
            }
            drop(arr);
        }
        t if t == TAG_STRING => {
            drop(Box::from_raw(raw as *mut RcString));
        }
        t if t == TAG_CLOSURE => {
            let clo = Box::from_raw(raw as *mut ClosureObj);
            // Release captured values
            for v in &clo.captures {
                rt_release(*v);
            }
            drop(clo);
        }
        t if t == TAG_PROMISE => {
            drop(Box::from_raw(raw as *mut RtPromise));
        }
        _ => {}
    }
    FREE_COUNT.fetch_add(1, Ordering::Relaxed);
}

/// Print memory stats at program exit
extern "C" fn rt_print_mem_stats() {
    let allocs = ALLOC_COUNT.load(Ordering::Relaxed);
    let frees = FREE_COUNT.load(Ordering::Relaxed);
    if allocs > 0 || frees > 0 {
        eprintln!(
            "  • Memory: {} allocs, {} frees, {} leaked",
            allocs,
            frees,
            allocs.saturating_sub(frees)
        );
    }
}

// ─── Allocation helpers (create with rc=1) ─────────────────────────────────

/// Allocate a new RcObject with rc=1
fn alloc_object(map: HashMap<String, u64>) -> u64 {
    ALLOC_COUNT.fetch_add(1, Ordering::Relaxed);
    let obj = Box::new(RcObject {
        rc: 1,
        data: RefCell::new(map),
    });
    let ptr = Box::into_raw(obj) as u64;
    TAG_OBJECT | (ptr & PTR_MASK)
}

/// Allocate a new RcArray with rc=1
fn alloc_array(vec: Vec<u64>) -> u64 {
    ALLOC_COUNT.fetch_add(1, Ordering::Relaxed);
    let arr = Box::new(RcArray {
        rc: 1,
        data: RefCell::new(vec),
    });
    let ptr = Box::into_raw(arr) as u64;
    TAG_ARRAY | (ptr & PTR_MASK)
}

/// Allocate a new RcString with rc=1
fn alloc_rc_string(s: String) -> u64 {
    ALLOC_COUNT.fetch_add(1, Ordering::Relaxed);
    let boxed = Box::new(RcString { rc: 1, data: s });
    let ptr = Box::into_raw(boxed) as u64;
    TAG_STRING | (ptr & PTR_MASK)
}

extern "C" fn rt_new_object() -> u64 {
    alloc_object(HashMap::new())
}

/// Object.keys(obj) → returns an array of key strings
extern "C" fn rt_object_keys(obj: u64) -> u64 {
    if (obj & TAG_TYPE_MASK) != TAG_OBJECT {
        // Return empty array for non-objects
        let arr: Vec<u64> = Vec::new();
        return alloc_array(arr);
    }
    let ptr = (obj & PTR_MASK) as *const HeapObject;
    let keys: Vec<u64> = unsafe {
        (*ptr)
            .borrow()
            .keys()
            .map(|k| alloc_rc_string(k.clone()))
            .collect()
    };
    alloc_array(keys)
}

/// Object.values(obj) → returns an array of values
extern "C" fn rt_object_values(obj: u64) -> u64 {
    if (obj & TAG_TYPE_MASK) != TAG_OBJECT {
        let arr: Vec<u64> = Vec::new();
        return alloc_array(arr);
    }
    let ptr = (obj & PTR_MASK) as *const HeapObject;
    let values: Vec<u64> = unsafe { (*ptr).borrow().values().cloned().collect() };
    alloc_array(values)
}

/// Object.entries(obj) → returns an array of [key, value] pairs
extern "C" fn rt_object_entries(obj: u64) -> u64 {
    if (obj & TAG_TYPE_MASK) != TAG_OBJECT {
        let arr: Vec<u64> = Vec::new();
        return alloc_array(arr);
    }
    let ptr = (obj & PTR_MASK) as *const HeapObject;
    let entries: Vec<u64> = unsafe {
        (*ptr)
            .borrow()
            .iter()
            .map(|(k, v)| {
                let k_str = Box::new(k.clone());
                let k_ptr = Box::into_raw(k_str) as u64;
                let k_val = TAG_STRING | (k_ptr & PTR_MASK);
                // Create a 2-element array [key, value]
                let pair = vec![k_val, *v];
                alloc_array(pair)
            })
            .collect()
    };
    alloc_array(entries)
}

/// Object.assign(target, source) → copies properties from source to target, returns target
extern "C" fn rt_object_assign(target: u64, source: u64) -> u64 {
    if (target & TAG_TYPE_MASK) != TAG_OBJECT || (source & TAG_TYPE_MASK) != TAG_OBJECT {
        return target;
    }
    let t_ptr = (target & PTR_MASK) as *const HeapObject;
    let s_ptr = (source & PTR_MASK) as *const HeapObject;
    unsafe {
        let src_entries: Vec<(String, u64)> = (*s_ptr)
            .borrow()
            .iter()
            .map(|(k, v)| (k.clone(), *v))
            .collect();
        for (k, v) in src_entries {
            (*t_ptr).borrow_mut().insert(k, v);
        }
    }
    target
}

/// JSON.stringify(value) → returns a NaN-boxed string containing the JSON representation
extern "C" fn rt_json_stringify(val: u64) -> u64 {
    fn stringify_value(v: u64) -> String {
        if v == TAG_NULL || v == TAG_UNDEFINED {
            return "null".to_string();
        }
        if v == TAG_TRUE {
            return "true".to_string();
        }
        if v == TAG_FALSE {
            return "false".to_string();
        }
        if (v & TAG_TYPE_MASK) == TAG_STRING {
            let ptr = (v & PTR_MASK) as *const RcString;
            if !ptr.is_null() {
                let s = unsafe { &*ptr };
                // Escape special characters
                let escaped = s
                    .replace('\\', "\\\\")
                    .replace('"', "\\\"")
                    .replace('\n', "\\n")
                    .replace('\r', "\\r")
                    .replace('\t', "\\t");
                return format!("\"{}\"", escaped);
            }
            return "null".to_string();
        }
        if (v & TAG_TYPE_MASK) == TAG_OBJECT {
            let ptr = (v & PTR_MASK) as *const HeapObject;
            if !ptr.is_null() {
                let map = unsafe { (*ptr).borrow() };
                let pairs: Vec<String> = map
                    .iter()
                    .map(|(k, val)| format!("\"{}\":{}", k, stringify_value(*val)))
                    .collect();
                return format!("{{{}}}", pairs.join(","));
            }
            return "null".to_string();
        }
        if (v & TAG_TYPE_MASK) == TAG_ARRAY {
            let ptr = (v & PTR_MASK) as *const HeapArray;
            if !ptr.is_null() {
                let arr = unsafe { (*ptr).borrow() };
                let elems: Vec<String> = arr.iter().map(|e| stringify_value(*e)).collect();
                return format!("[{}]", elems.join(","));
            }
            return "null".to_string();
        }
        // Number
        let f = f64::from_bits(v);
        if f.is_infinite() || f.is_nan() {
            return "null".to_string();
        }
        if f == f.floor() && f.abs() < 1e15 {
            format!("{}", f as i64)
        } else {
            format!("{}", f)
        }
    }

    let json = stringify_value(val);
    box_string(json)
}

/// JSON.parse(str) → returns a NaN-boxed value tree parsed from JSON string
extern "C" fn rt_json_parse(val: u64) -> u64 {
    if (val & TAG_TYPE_MASK) != TAG_STRING {
        return TAG_UNDEFINED;
    }
    let ptr = (val & PTR_MASK) as *const RcString;
    if ptr.is_null() {
        return TAG_UNDEFINED;
    }
    let s = unsafe { &*ptr };
    let bytes = s.as_bytes();
    let mut pos = 0;

    fn skip_ws(bytes: &[u8], pos: &mut usize) {
        while *pos < bytes.len()
            && (bytes[*pos] == b' '
                || bytes[*pos] == b'\n'
                || bytes[*pos] == b'\r'
                || bytes[*pos] == b'\t')
        {
            *pos += 1;
        }
    }

    fn parse_value(bytes: &[u8], pos: &mut usize) -> u64 {
        skip_ws(bytes, pos);
        if *pos >= bytes.len() {
            return TAG_UNDEFINED;
        }
        match bytes[*pos] {
            b'"' => parse_string(bytes, pos),
            b'{' => parse_object(bytes, pos),
            b'[' => parse_array(bytes, pos),
            b't' => {
                if bytes[*pos..].starts_with(b"true") {
                    *pos += 4;
                    TAG_TRUE
                } else {
                    TAG_UNDEFINED
                }
            }
            b'f' => {
                if bytes[*pos..].starts_with(b"false") {
                    *pos += 5;
                    TAG_FALSE
                } else {
                    TAG_UNDEFINED
                }
            }
            b'n' => {
                if bytes[*pos..].starts_with(b"null") {
                    *pos += 4;
                    TAG_NULL
                } else {
                    TAG_UNDEFINED
                }
            }
            b'-' | b'0'..=b'9' => parse_number(bytes, pos),
            _ => TAG_UNDEFINED,
        }
    }

    fn parse_string(bytes: &[u8], pos: &mut usize) -> u64 {
        *pos += 1; // skip opening "
        let mut result = String::new();
        while *pos < bytes.len() && bytes[*pos] != b'"' {
            if bytes[*pos] == b'\\' && *pos + 1 < bytes.len() {
                *pos += 1;
                match bytes[*pos] {
                    b'n' => result.push('\n'),
                    b'r' => result.push('\r'),
                    b't' => result.push('\t'),
                    b'"' => result.push('"'),
                    b'\\' => result.push('\\'),
                    b'/' => result.push('/'),
                    _ => {
                        result.push('\\');
                        result.push(bytes[*pos] as char);
                    }
                }
            } else {
                result.push(bytes[*pos] as char);
            }
            *pos += 1;
        }
        if *pos < bytes.len() {
            *pos += 1; // skip closing "
        }
        box_string(result)
    }

    fn parse_number(bytes: &[u8], pos: &mut usize) -> u64 {
        let start = *pos;
        if bytes[*pos] == b'-' {
            *pos += 1;
        }
        while *pos < bytes.len() && bytes[*pos].is_ascii_digit() {
            *pos += 1;
        }
        if *pos < bytes.len() && bytes[*pos] == b'.' {
            *pos += 1;
            while *pos < bytes.len() && bytes[*pos].is_ascii_digit() {
                *pos += 1;
            }
        }
        if *pos < bytes.len() && (bytes[*pos] == b'e' || bytes[*pos] == b'E') {
            *pos += 1;
            if *pos < bytes.len() && (bytes[*pos] == b'+' || bytes[*pos] == b'-') {
                *pos += 1;
            }
            while *pos < bytes.len() && bytes[*pos].is_ascii_digit() {
                *pos += 1;
            }
        }
        let num_str = std::str::from_utf8(&bytes[start..*pos]).unwrap_or("0");
        let f: f64 = num_str.parse().unwrap_or(0.0);
        f.to_bits()
    }

    fn parse_object(bytes: &[u8], pos: &mut usize) -> u64 {
        *pos += 1; // skip {
        let mut map = HashMap::new();
        skip_ws(bytes, pos);
        if *pos < bytes.len() && bytes[*pos] == b'}' {
            *pos += 1;
            return alloc_object(map);
        }
        loop {
            skip_ws(bytes, pos);
            if *pos >= bytes.len() || bytes[*pos] != b'"' {
                break;
            }
            // Parse key as raw string
            *pos += 1;
            let mut key = String::new();
            while *pos < bytes.len() && bytes[*pos] != b'"' {
                key.push(bytes[*pos] as char);
                *pos += 1;
            }
            if *pos < bytes.len() {
                *pos += 1; // skip "
            }
            skip_ws(bytes, pos);
            if *pos < bytes.len() && bytes[*pos] == b':' {
                *pos += 1;
            }
            let value = parse_value(bytes, pos);
            map.insert(key, value);
            skip_ws(bytes, pos);
            if *pos < bytes.len() && bytes[*pos] == b',' {
                *pos += 1;
            } else {
                break;
            }
        }
        skip_ws(bytes, pos);
        if *pos < bytes.len() && bytes[*pos] == b'}' {
            *pos += 1;
        }
        alloc_object(map)
    }

    fn parse_array(bytes: &[u8], pos: &mut usize) -> u64 {
        *pos += 1; // skip [
        let mut elements: Vec<u64> = Vec::new();
        skip_ws(bytes, pos);
        if *pos < bytes.len() && bytes[*pos] == b']' {
            *pos += 1;
            return alloc_array(elements);
        }
        loop {
            let value = parse_value(bytes, pos);
            elements.push(value);
            skip_ws(bytes, pos);
            if *pos < bytes.len() && bytes[*pos] == b',' {
                *pos += 1;
            } else {
                break;
            }
        }
        skip_ws(bytes, pos);
        if *pos < bytes.len() && bytes[*pos] == b']' {
            *pos += 1;
        }
        alloc_array(elements)
    }

    parse_value(bytes, &mut pos)
}

/// Array.isArray(value) → TAG_TRUE if value is an array, TAG_FALSE otherwise
extern "C" fn rt_array_is_array(val: u64) -> u64 {
    if (val & TAG_TYPE_MASK) == TAG_ARRAY {
        TAG_TRUE
    } else {
        TAG_FALSE
    }
}

/// Date.now() → returns current timestamp in milliseconds as f64
extern "C" fn rt_date_now() -> u64 {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    let ms = now.as_millis() as f64;
    ms.to_bits()
}

// ═══════════════════════════════════════════════════════════════════════════
// Date object support
// ═══════════════════════════════════════════════════════════════════════════

struct RcDate {
    rc: usize,
    timestamp_ms: f64,
}

/// new Date() or new Date(ms)
extern "C" fn rt_date_new(arg_count: u64, ms_val: u64) -> u64 {
    ALLOC_COUNT.fetch_add(1, Ordering::Relaxed);
    let timestamp_ms = if arg_count == 0 {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default();
        now.as_millis() as f64
    } else {
        f64::from_bits(ms_val)
    };
    let d = Box::new(RcDate {
        rc: 1,
        timestamp_ms,
    });
    let ptr = Box::into_raw(d) as u64;
    TAG_DATE | (ptr & PTR_MASK)
}

/// Date.getTime() → ms as f64
extern "C" fn rt_date_get_time(date_val: u64) -> u64 {
    if (date_val & TAG_TYPE_MASK) != TAG_DATE {
        return f64::NAN.to_bits();
    }
    let ptr = (date_val & PTR_MASK) as *const RcDate;
    if ptr.is_null() {
        return f64::NAN.to_bits();
    }
    let d = unsafe { &*ptr };
    d.timestamp_ms.to_bits()
}

// Helper: decompose timestamp_ms into (year, month, day, hours, minutes, seconds)
fn decompose_timestamp(ms: f64) -> (i32, u32, u32, u32, u32, u32) {
    let total_secs = (ms / 1000.0).floor() as i64;
    let secs_in_day: i64 = 86400;
    let mut days = total_secs.div_euclid(secs_in_day);
    let time_of_day = total_secs.rem_euclid(secs_in_day) as u32;
    let hours = time_of_day / 3600;
    let minutes = (time_of_day % 3600) / 60;
    let seconds = time_of_day % 60;

    // Days since epoch (1970-01-01) to (year, month, day)
    // Algorithm from Howard Hinnant's civil_from_days
    days += 719468;
    let era = if days >= 0 { days } else { days - 146096 } / 146097;
    let doe = (days - era * 146097) as u32; // day of era [0, 146096]
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365; // year of era
    let y = (yoe as i64 + era * 400) as i32;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100); // day of year [0, 365]
    let mp = (5 * doy + 2) / 153; // [0, 11]
    let d = doy - (153 * mp + 2) / 5 + 1; // day [1, 31]
    let m = if mp < 10 { mp + 3 } else { mp - 9 }; // month [1, 12]
    let year = if m <= 2 { y + 1 } else { y };
    (year, m, d, hours, minutes, seconds)
}

extern "C" fn rt_date_get_full_year(date_val: u64) -> u64 {
    if (date_val & TAG_TYPE_MASK) != TAG_DATE {
        return f64::NAN.to_bits();
    }
    let d = unsafe { &*((date_val & PTR_MASK) as *const RcDate) };
    let (year, _, _, _, _, _) = decompose_timestamp(d.timestamp_ms);
    (year as f64).to_bits()
}

extern "C" fn rt_date_get_month(date_val: u64) -> u64 {
    if (date_val & TAG_TYPE_MASK) != TAG_DATE {
        return f64::NAN.to_bits();
    }
    let d = unsafe { &*((date_val & PTR_MASK) as *const RcDate) };
    let (_, month, _, _, _, _) = decompose_timestamp(d.timestamp_ms);
    ((month - 1) as f64).to_bits() // JS months are 0-indexed
}

extern "C" fn rt_date_get_date(date_val: u64) -> u64 {
    if (date_val & TAG_TYPE_MASK) != TAG_DATE {
        return f64::NAN.to_bits();
    }
    let d = unsafe { &*((date_val & PTR_MASK) as *const RcDate) };
    let (_, _, day, _, _, _) = decompose_timestamp(d.timestamp_ms);
    (day as f64).to_bits()
}

extern "C" fn rt_date_get_hours(date_val: u64) -> u64 {
    if (date_val & TAG_TYPE_MASK) != TAG_DATE {
        return f64::NAN.to_bits();
    }
    let d = unsafe { &*((date_val & PTR_MASK) as *const RcDate) };
    let (_, _, _, hours, _, _) = decompose_timestamp(d.timestamp_ms);
    (hours as f64).to_bits()
}

extern "C" fn rt_date_get_minutes(date_val: u64) -> u64 {
    if (date_val & TAG_TYPE_MASK) != TAG_DATE {
        return f64::NAN.to_bits();
    }
    let d = unsafe { &*((date_val & PTR_MASK) as *const RcDate) };
    let (_, _, _, _, minutes, _) = decompose_timestamp(d.timestamp_ms);
    (minutes as f64).to_bits()
}

extern "C" fn rt_date_get_seconds(date_val: u64) -> u64 {
    if (date_val & TAG_TYPE_MASK) != TAG_DATE {
        return f64::NAN.to_bits();
    }
    let d = unsafe { &*((date_val & PTR_MASK) as *const RcDate) };
    let (_, _, _, _, _, seconds) = decompose_timestamp(d.timestamp_ms);
    (seconds as f64).to_bits()
}

extern "C" fn rt_date_to_iso_string(date_val: u64) -> u64 {
    if (date_val & TAG_TYPE_MASK) != TAG_DATE {
        return TAG_UNDEFINED;
    }
    let d = unsafe { &*((date_val & PTR_MASK) as *const RcDate) };
    let (year, month, day, hours, minutes, seconds) = decompose_timestamp(d.timestamp_ms);
    let ms_frac = ((d.timestamp_ms % 1000.0).abs()) as u32;
    let iso = format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}.{:03}Z",
        year, month, day, hours, minutes, seconds, ms_frac
    );
    box_string(iso)
}

/// Number.parseInt(str) → NaN-boxed f64
extern "C" fn rt_number_parse_int(val: u64) -> u64 {
    let s = unbox_to_string(val);
    let trimmed = s.trim();
    // Handle hex prefix
    if trimmed.starts_with("0x") || trimmed.starts_with("0X") {
        if let Ok(n) = i64::from_str_radix(&trimmed[2..], 16) {
            return (n as f64).to_bits();
        }
    }
    // Parse as decimal, stopping at first non-numeric char
    let mut end = 0;
    for (i, c) in trimmed.char_indices() {
        if c.is_ascii_digit() || (i == 0 && c == '-') || (i == 0 && c == '+') {
            end = i + c.len_utf8();
        } else {
            break;
        }
    }
    if end == 0 {
        return f64::NAN.to_bits();
    }
    match trimmed[..end].parse::<f64>() {
        Ok(n) => n.trunc().to_bits(),
        Err(_) => f64::NAN.to_bits(),
    }
}

/// Number.parseFloat(str) → NaN-boxed f64
extern "C" fn rt_number_parse_float(val: u64) -> u64 {
    let s = unbox_to_string(val);
    match s.trim().parse::<f64>() {
        Ok(n) => n.to_bits(),
        Err(_) => f64::NAN.to_bits(),
    }
}

/// Number.isNaN(val) → TAG_TRUE/TAG_FALSE
extern "C" fn rt_number_is_nan(val: u64) -> u64 {
    // In our NaN-boxing, tagged values (string/object/array/etc) have specific
    // tag patterns. For isNaN, we just interpret the bits as f64 — IEEE NaN
    // (0/0) will be detected, and tagged pointers happen to decode as NaN too
    // but that's actually correct (non-numbers should return false for
    // Number.isNaN, but our tagged values aren't passed here in practice).
    let f = f64::from_bits(val);
    if f.is_nan() {
        TAG_TRUE
    } else {
        TAG_FALSE
    }
}

/// Number.isFinite(val) → TAG_TRUE/TAG_FALSE
extern "C" fn rt_number_is_finite(val: u64) -> u64 {
    let f = f64::from_bits(val);
    if f.is_finite() {
        TAG_TRUE
    } else {
        TAG_FALSE
    }
}

/// Array.from(val) → creates a new array from a string or arraylike
extern "C" fn rt_array_from(val: u64) -> u64 {
    let tag = val & TAG_TYPE_MASK;
    if tag == TAG_STRING {
        // String → array of single-character strings
        let sp = (val & PTR_MASK) as *const RcString;
        if sp.is_null() {
            return TAG_ARRAY;
        }
        let s = unsafe { &*sp };
        let chars: Vec<u64> = s.chars().map(|c| box_string(c.to_string())).collect();
        alloc_array(chars)
    } else if tag == TAG_ARRAY {
        // Array → shallow clone
        let ap = (val & PTR_MASK) as *const HeapArray;
        if ap.is_null() {
            return TAG_ARRAY;
        }
        let cloned = unsafe { (*ap).borrow().clone() };
        alloc_array(cloned)
    } else {
        // Return empty array for unsupported types
        alloc_array(Vec::<u64>::new())
    }
}

/// String.fromCharCode(code) → NaN-boxed string
extern "C" fn rt_string_from_char_code(code: u64) -> u64 {
    let n = f64::from_bits(code) as u32;
    if let Some(c) = char::from_u32(n) {
        box_string(c.to_string())
    } else {
        box_string(String::new())
    }
}

extern "C" fn rt_set_field(obj: u64, field_ptr: u64, field_len: u64, value: u64) {
    if (obj & TAG_TYPE_MASK) != TAG_OBJECT {
        return;
    }
    let ptr = (obj & PTR_MASK) as *const HeapObject;
    if ptr.is_null() {
        return;
    }
    let field = unsafe {
        let slice = std::slice::from_raw_parts(field_ptr as *const u8, field_len as usize);
        std::str::from_utf8_unchecked(slice).to_string()
    };
    unsafe {
        (*ptr).borrow_mut().insert(field, value);
    }
}

extern "C" fn rt_get_field(obj: u64, field_ptr: u64, field_len: u64) -> u64 {
    let field = unsafe {
        let slice = std::slice::from_raw_parts(field_ptr as *const u8, field_len as usize);
        std::str::from_utf8_unchecked(slice)
    };

    let tag = obj & TAG_TYPE_MASK;

    // Handle .length on arrays
    if tag == TAG_ARRAY && field == "length" {
        let ptr = (obj & PTR_MASK) as *const HeapArray;
        if !ptr.is_null() {
            let len = unsafe { (*ptr).borrow().len() };
            return (len as f64).to_bits();
        }
        return TAG_UNDEFINED;
    }

    // Handle .length on strings
    if tag == TAG_STRING && field == "length" {
        let ptr = (obj & PTR_MASK) as *const RcString;
        if !ptr.is_null() {
            let len = unsafe { (&*ptr).len() };
            return (len as f64).to_bits();
        }
        return TAG_UNDEFINED;
    }

    // Standard object field access
    if tag != TAG_OBJECT {
        return TAG_UNDEFINED;
    }
    let ptr = (obj & PTR_MASK) as *const HeapObject;
    if ptr.is_null() {
        return TAG_UNDEFINED;
    }
    unsafe {
        (*ptr)
            .data
            .borrow()
            .get(field)
            .copied()
            .unwrap_or(TAG_UNDEFINED)
    }
}

extern "C" fn rt_new_array(
    argc: u64,
    a0: u64,
    a1: u64,
    a2: u64,
    a3: u64,
    a4: u64,
    a5: u64,
    a6: u64,
    a7: u64,
) -> u64 {
    let args = [a0, a1, a2, a3, a4, a5, a6, a7];
    let n = argc as usize;
    let elements: Vec<u64> = args[..n.min(8)].to_vec();
    alloc_array(elements)
}

extern "C" fn rt_get_index(arr: u64, idx: u64) -> u64 {
    if (arr & TAG_TYPE_MASK) != TAG_ARRAY {
        return TAG_UNDEFINED;
    }
    let ptr = (arr & PTR_MASK) as *const HeapArray;
    if ptr.is_null() {
        return TAG_UNDEFINED;
    }
    // idx is NaN-boxed f64 — unbox it
    let index = f64::from_bits(idx) as usize;
    unsafe {
        (*ptr)
            .data
            .borrow()
            .get(index)
            .copied()
            .unwrap_or(TAG_UNDEFINED)
    }
}

// ═══════════════════════════════════════════════════════════════════════════
// Method dispatch
// ═══════════════════════════════════════════════════════════════════════════

// Method ID constants for JIT dispatch
const METHOD_PUSH: u64 = 1;
const METHOD_POP: u64 = 2;
const METHOD_LENGTH: u64 = 3;
const METHOD_INDEXOF: u64 = 4;
const METHOD_INCLUDES: u64 = 5;
const METHOD_SHIFT: u64 = 6;
const METHOD_SLICE: u64 = 7;
const METHOD_CONCAT: u64 = 8;
const METHOD_REVERSE: u64 = 9;
const METHOD_JOIN: u64 = 10;
const METHOD_TOSTRING: u64 = 11;
const METHOD_MAP: u64 = 12;
const METHOD_FILTER: u64 = 13;
const METHOD_REDUCE: u64 = 14;
const METHOD_FOREACH: u64 = 15;
const METHOD_STARTSWITH: u64 = 16;
const METHOD_ENDSWITH: u64 = 17;
const METHOD_TRIM: u64 = 18;
const METHOD_TOLOWERCASE: u64 = 19;
const METHOD_TOUPPERCASE: u64 = 20;
const METHOD_SPLIT: u64 = 21;
const METHOD_REPLACE: u64 = 22;
const METHOD_SUBSTRING: u64 = 23;
const METHOD_CHARAT: u64 = 24;
const METHOD_FIND: u64 = 25;
const METHOD_FINDINDEX: u64 = 26;
const METHOD_SOME: u64 = 27;
const METHOD_EVERY: u64 = 28;
const METHOD_SORT: u64 = 29;
const METHOD_CHARCODEAT: u64 = 30;
const METHOD_REPEAT: u64 = 31;
const METHOD_PADSTART: u64 = 32;
const METHOD_PADEND: u64 = 33;
const METHOD_AT: u64 = 34;
const METHOD_SPLICE: u64 = 35;
const METHOD_FLAT: u64 = 36;

/// Method call dispatcher: rt_call_method(object, method_id, argc, a0..a7) → result
extern "C" fn rt_call_method(
    obj: u64,
    method_id: u64,
    argc: u64,
    a0: u64,
    a1: u64,
    a2: u64,
    a3: u64,
    a4: u64,
) -> u64 {
    let tag = obj & TAG_TYPE_MASK;

    match tag {
        TAG_ARRAY => {
            let ptr = (obj & PTR_MASK) as *const HeapArray;
            if ptr.is_null() {
                return TAG_UNDEFINED;
            }
            match method_id {
                METHOD_PUSH => {
                    let n = argc as usize;
                    unsafe {
                        let mut arr = (*ptr).borrow_mut();
                        if n >= 1 {
                            arr.push(a0);
                        }
                        if n >= 2 {
                            arr.push(a1);
                        }
                        // Return new length as f64
                        arr.len() as f64
                    }
                    .to_bits()
                }
                METHOD_POP => unsafe { (*ptr).borrow_mut().pop().unwrap_or(TAG_UNDEFINED) },
                METHOD_SHIFT => unsafe {
                    let mut arr = (*ptr).borrow_mut();
                    if arr.is_empty() {
                        TAG_UNDEFINED
                    } else {
                        arr.remove(0)
                    }
                },
                METHOD_LENGTH => {
                    let len = unsafe { (*ptr).borrow().len() };
                    (len as f64).to_bits()
                }
                METHOD_INDEXOF => {
                    let target = a0;
                    let idx = unsafe { (*ptr).borrow().iter().position(|&v| v == target) };
                    match idx {
                        Some(i) => (i as f64).to_bits(),
                        None => (-1.0f64).to_bits(),
                    }
                }
                METHOD_INCLUDES => {
                    let target = a0;
                    let found = unsafe { (*ptr).borrow().iter().any(|&v| v == target) };
                    if found {
                        TAG_TRUE
                    } else {
                        TAG_FALSE
                    }
                }
                METHOD_REVERSE => {
                    unsafe {
                        (*ptr).borrow_mut().reverse();
                    }
                    obj // return the array itself
                }
                METHOD_SLICE => {
                    let start = if argc >= 1 {
                        f64::from_bits(a0) as usize
                    } else {
                        0
                    };
                    let arr_ref = unsafe { (*ptr).borrow() };
                    let end = if argc >= 2 {
                        (f64::from_bits(a1) as usize).min(arr_ref.len())
                    } else {
                        arr_ref.len()
                    };
                    let sliced: Vec<u64> = arr_ref[start..end.min(arr_ref.len())].to_vec();
                    drop(arr_ref);
                    alloc_array(sliced)
                }
                METHOD_CONCAT => {
                    if argc >= 1 && (a0 & TAG_TYPE_MASK) == TAG_ARRAY {
                        let other_ptr = (a0 & PTR_MASK) as *const HeapArray;
                        let mut new_elems = unsafe { (*ptr).borrow().clone() };
                        if !other_ptr.is_null() {
                            new_elems.extend(unsafe { (*other_ptr).borrow().iter() });
                        }
                        alloc_array(new_elems)
                    } else {
                        obj
                    }
                }
                METHOD_JOIN => {
                    let sep = if argc >= 1 {
                        unbox_to_string(a0)
                    } else {
                        ",".to_string()
                    };
                    let parts: Vec<String> = unsafe {
                        (*ptr)
                            .borrow()
                            .iter()
                            .map(|v| {
                                let val = unbox_value(*v);
                                format_value(&val)
                            })
                            .collect()
                    };
                    let joined = parts.join(&sep);
                    box_string(joined)
                }
                METHOD_MAP => {
                    let callback = a0;
                    let elements = unsafe { (*ptr).borrow().clone() };
                    let mut results = Vec::with_capacity(elements.len());
                    for (i, elem) in elements.iter().enumerate() {
                        let idx_val = (i as f64).to_bits();
                        let result = rt_call_closure(callback, 2, *elem, idx_val, 0, 0, 0, 0, 0, 0);
                        results.push(result);
                    }
                    alloc_array(results)
                }
                METHOD_FILTER => {
                    let callback = a0;
                    let elements = unsafe { (*ptr).borrow().clone() };
                    let mut results = Vec::new();
                    for (i, elem) in elements.iter().enumerate() {
                        let idx_val = (i as f64).to_bits();
                        let result = rt_call_closure(callback, 2, *elem, idx_val, 0, 0, 0, 0, 0, 0);
                        // Accept both TAG_TRUE and truthy f64 values
                        let is_truthy = result == TAG_TRUE
                            || (result != TAG_FALSE
                                && result != TAG_NULL
                                && result != TAG_UNDEFINED
                                && {
                                    let f = f64::from_bits(result);
                                    f != 0.0 && !f.is_nan()
                                });
                        if is_truthy {
                            results.push(*elem);
                        }
                    }
                    alloc_array(results)
                }
                METHOD_REDUCE => {
                    let callback = a0;
                    let elements = unsafe { (*ptr).borrow().clone() };
                    let (start_idx, mut acc) = if argc >= 2 {
                        (0, a1)
                    } else if !elements.is_empty() {
                        (1, elements[0])
                    } else {
                        return TAG_UNDEFINED;
                    };
                    for (i, elem) in elements.iter().enumerate().skip(start_idx) {
                        let idx_val = (i as f64).to_bits();
                        acc = rt_call_closure(callback, 3, acc, *elem, idx_val, 0, 0, 0, 0, 0);
                    }
                    acc
                }
                METHOD_FOREACH => {
                    let callback = a0;
                    let elements = unsafe { (*ptr).borrow().clone() };
                    for (i, elem) in elements.iter().enumerate() {
                        let idx_val = (i as f64).to_bits();
                        rt_call_closure(callback, 2, *elem, idx_val, 0, 0, 0, 0, 0, 0);
                    }
                    TAG_UNDEFINED
                }
                METHOD_FIND => {
                    let callback = a0;
                    let elements = unsafe { (*ptr).borrow().clone() };
                    for (i, elem) in elements.iter().enumerate() {
                        let idx_val = (i as f64).to_bits();
                        let result = rt_call_closure(callback, 2, *elem, idx_val, 0, 0, 0, 0, 0, 0);
                        let is_truthy = result == TAG_TRUE
                            || (result != TAG_FALSE
                                && result != TAG_NULL
                                && result != TAG_UNDEFINED
                                && {
                                    let f = f64::from_bits(result);
                                    f != 0.0 && !f.is_nan()
                                });
                        if is_truthy {
                            return *elem;
                        }
                    }
                    TAG_UNDEFINED
                }
                METHOD_FINDINDEX => {
                    let callback = a0;
                    let elements = unsafe { (*ptr).borrow().clone() };
                    for (i, elem) in elements.iter().enumerate() {
                        let idx_val = (i as f64).to_bits();
                        let result = rt_call_closure(callback, 2, *elem, idx_val, 0, 0, 0, 0, 0, 0);
                        let is_truthy = result == TAG_TRUE
                            || (result != TAG_FALSE
                                && result != TAG_NULL
                                && result != TAG_UNDEFINED
                                && {
                                    let f = f64::from_bits(result);
                                    f != 0.0 && !f.is_nan()
                                });
                        if is_truthy {
                            return (i as f64).to_bits();
                        }
                    }
                    (-1.0f64).to_bits()
                }
                METHOD_SOME => {
                    let callback = a0;
                    let elements = unsafe { (*ptr).borrow().clone() };
                    for (i, elem) in elements.iter().enumerate() {
                        let idx_val = (i as f64).to_bits();
                        let result = rt_call_closure(callback, 2, *elem, idx_val, 0, 0, 0, 0, 0, 0);
                        let is_truthy = result == TAG_TRUE
                            || (result != TAG_FALSE
                                && result != TAG_NULL
                                && result != TAG_UNDEFINED
                                && {
                                    let f = f64::from_bits(result);
                                    f != 0.0 && !f.is_nan()
                                });
                        if is_truthy {
                            return TAG_TRUE;
                        }
                    }
                    TAG_FALSE
                }
                METHOD_EVERY => {
                    let callback = a0;
                    let elements = unsafe { (*ptr).borrow().clone() };
                    for (i, elem) in elements.iter().enumerate() {
                        let idx_val = (i as f64).to_bits();
                        let result = rt_call_closure(callback, 2, *elem, idx_val, 0, 0, 0, 0, 0, 0);
                        let is_truthy = result == TAG_TRUE
                            || (result != TAG_FALSE
                                && result != TAG_NULL
                                && result != TAG_UNDEFINED
                                && {
                                    let f = f64::from_bits(result);
                                    f != 0.0 && !f.is_nan()
                                });
                        if !is_truthy {
                            return TAG_FALSE;
                        }
                    }
                    TAG_TRUE
                }
                METHOD_SORT => {
                    // Sort array in-place (numeric sort by default)
                    let mut elements = unsafe { (*ptr).borrow().clone() };
                    elements.sort_by(|a, b| {
                        let fa = f64::from_bits(*a);
                        let fb = f64::from_bits(*b);
                        fa.partial_cmp(&fb).unwrap_or(std::cmp::Ordering::Equal)
                    });
                    *unsafe { (*ptr).borrow_mut() } = elements;
                    obj
                }
                METHOD_AT => {
                    let idx_raw = f64::from_bits(a0) as i64;
                    let arr_ref = unsafe { (*ptr).borrow() };
                    let len = arr_ref.len() as i64;
                    let actual = if idx_raw < 0 { len + idx_raw } else { idx_raw };
                    if actual >= 0 && (actual as usize) < arr_ref.len() {
                        arr_ref[actual as usize]
                    } else {
                        TAG_UNDEFINED
                    }
                }
                METHOD_SPLICE => {
                    // splice(start, deleteCount, ...items)
                    let start_raw = f64::from_bits(a0) as i64;
                    let mut arr_ref = unsafe { (*ptr).borrow_mut() };
                    let len = arr_ref.len() as i64;
                    let start = if start_raw < 0 {
                        (len + start_raw).max(0) as usize
                    } else {
                        (start_raw as usize).min(arr_ref.len())
                    };
                    let delete_count = if argc >= 2 {
                        (f64::from_bits(a1) as usize).min(arr_ref.len() - start)
                    } else {
                        arr_ref.len() - start
                    };
                    // Remove deleted elements, collect them
                    let removed: Vec<u64> = arr_ref.drain(start..start + delete_count).collect();
                    // Insert new items (a2..a4)
                    let extra_args = [a2, a3, a4];
                    for i in 0..((argc as usize).saturating_sub(2).min(3)) {
                        arr_ref.insert(start + i, extra_args[i]);
                    }
                    drop(arr_ref);
                    // Return array of removed elements
                    alloc_array(removed)
                }
                METHOD_FLAT => {
                    // flat(depth=1): flatten one level
                    let depth = if argc >= 1 {
                        f64::from_bits(a0) as usize
                    } else {
                        1
                    };
                    fn flatten_array(val: u64, depth: usize, out: &mut Vec<u64>) {
                        if depth > 0 && (val & TAG_TYPE_MASK) == TAG_ARRAY {
                            let arr_ptr = (val & PTR_MASK) as *const HeapArray;
                            if !arr_ptr.is_null() {
                                let elems = unsafe { (*arr_ptr).borrow().clone() };
                                for elem in elems {
                                    flatten_array(elem, depth - 1, out);
                                }
                            }
                        } else {
                            out.push(val);
                        }
                    }
                    let elements = unsafe { (*ptr).borrow().clone() };
                    let mut result = Vec::new();
                    for elem in elements {
                        flatten_array(elem, depth, &mut result);
                    }
                    alloc_array(result)
                }
                METHOD_TOSTRING => {
                    let arr_ref = unsafe { (*ptr).borrow() };
                    let parts: Vec<String> = arr_ref
                        .iter()
                        .map(|&v| {
                            let tag = v & TAG_TYPE_MASK;
                            if tag == TAG_STRING {
                                let sp = (v & PTR_MASK) as *const RcString;
                                if !sp.is_null() {
                                    unsafe { (*sp).data.clone() }
                                } else {
                                    String::new()
                                }
                            } else if v == TAG_NULL || v == TAG_UNDEFINED {
                                String::new()
                            } else if v == TAG_TRUE {
                                "true".to_string()
                            } else if v == TAG_FALSE {
                                "false".to_string()
                            } else {
                                let f = f64::from_bits(v);
                                if f == f.floor() && f.abs() < 1e15 {
                                    format!("{}", f as i64)
                                } else {
                                    format!("{}", f)
                                }
                            }
                        })
                        .collect();
                    box_string(parts.join(","))
                }
                _ => TAG_UNDEFINED,
            }
        }
        TAG_STRING => {
            let str_ptr = (obj & PTR_MASK) as *const RcString;
            if str_ptr.is_null() {
                return TAG_UNDEFINED;
            }
            let s = unsafe { &*str_ptr };
            match method_id {
                METHOD_LENGTH => (s.len() as f64).to_bits(),
                METHOD_INDEXOF => {
                    let target = unbox_to_string(a0);
                    match s.find(&target) {
                        Some(i) => (i as f64).to_bits(),
                        None => (-1.0f64).to_bits(),
                    }
                }
                METHOD_INCLUDES => {
                    let target = unbox_to_string(a0);
                    if s.contains(&target) {
                        TAG_TRUE
                    } else {
                        TAG_FALSE
                    }
                }
                METHOD_SLICE => {
                    let start = if argc >= 1 {
                        f64::from_bits(a0) as usize
                    } else {
                        0
                    };
                    let end = if argc >= 2 {
                        f64::from_bits(a1) as usize
                    } else {
                        s.len()
                    };
                    let sliced = &s[start.min(s.len())..end.min(s.len())];
                    box_string(sliced.to_string())
                }
                METHOD_TOSTRING => obj,
                METHOD_STARTSWITH => {
                    let target = unbox_to_string(a0);
                    if s.starts_with(&target) {
                        TAG_TRUE
                    } else {
                        TAG_FALSE
                    }
                }
                METHOD_ENDSWITH => {
                    let target = unbox_to_string(a0);
                    if s.ends_with(&target) {
                        TAG_TRUE
                    } else {
                        TAG_FALSE
                    }
                }
                METHOD_TRIM => box_string(s.trim().to_string()),
                METHOD_TOLOWERCASE => box_string(s.to_lowercase()),
                METHOD_TOUPPERCASE => box_string(s.to_uppercase()),
                METHOD_SPLIT => {
                    let sep = unbox_to_string(a0);
                    let parts: Vec<u64> =
                        s.split(&sep).map(|p| box_string(p.to_string())).collect();
                    alloc_array(parts)
                }
                METHOD_REPLACE => {
                    let search = unbox_to_string(a0);
                    let replacement = unbox_to_string(a1);
                    box_string(s.replacen(&search, &replacement, 1))
                }
                METHOD_SUBSTRING => {
                    let start = if argc >= 1 {
                        f64::from_bits(a0) as usize
                    } else {
                        0
                    };
                    let end = if argc >= 2 {
                        f64::from_bits(a1) as usize
                    } else {
                        s.len()
                    };
                    let sliced = &s[start.min(s.len())..end.min(s.len())];
                    box_string(sliced.to_string())
                }
                METHOD_CHARAT => {
                    let idx = f64::from_bits(a0) as usize;
                    if idx < s.len() {
                        box_string(s.chars().nth(idx).unwrap().to_string())
                    } else {
                        box_string(String::new())
                    }
                }
                METHOD_CHARCODEAT => {
                    let idx = f64::from_bits(a0) as usize;
                    if let Some(ch) = s.chars().nth(idx) {
                        (ch as u32 as f64).to_bits()
                    } else {
                        f64::NAN.to_bits()
                    }
                }
                METHOD_REPEAT => {
                    let count = f64::from_bits(a0) as usize;
                    box_string(s.repeat(count))
                }
                METHOD_PADSTART => {
                    let target_len = f64::from_bits(a0) as usize;
                    if s.len() >= target_len {
                        box_string(s.to_string())
                    } else {
                        let pad_str = if argc >= 2 && (a1 & TAG_TYPE_MASK) == TAG_STRING {
                            let pad_ptr = (a1 & PTR_MASK) as *const RcString;
                            if !pad_ptr.is_null() {
                                unsafe { (*pad_ptr).data.clone() }
                            } else {
                                " ".to_string()
                            }
                        } else {
                            " ".to_string()
                        };
                        let pad_needed = target_len - s.len();
                        let mut padding = String::new();
                        while padding.len() < pad_needed {
                            padding.push_str(&pad_str);
                        }
                        padding.truncate(pad_needed);
                        box_string(format!("{}{}", padding, &*s))
                    }
                }
                METHOD_PADEND => {
                    let target_len = f64::from_bits(a0) as usize;
                    if s.len() >= target_len {
                        box_string(s.to_string())
                    } else {
                        let pad_str = if argc >= 2 && (a1 & TAG_TYPE_MASK) == TAG_STRING {
                            let pad_ptr = (a1 & PTR_MASK) as *const RcString;
                            if !pad_ptr.is_null() {
                                unsafe { (*pad_ptr).data.clone() }
                            } else {
                                " ".to_string()
                            }
                        } else {
                            " ".to_string()
                        };
                        let pad_needed = target_len - s.len();
                        let mut result = s.to_string();
                        while result.len() < s.len() + pad_needed {
                            result.push_str(&pad_str);
                        }
                        result.truncate(target_len);
                        box_string(result)
                    }
                }
                METHOD_AT => {
                    let idx_raw = f64::from_bits(a0) as i64;
                    let len = s.chars().count() as i64;
                    let actual = if idx_raw < 0 { len + idx_raw } else { idx_raw };
                    if actual >= 0 && (actual as usize) < s.chars().count() {
                        box_string(s.chars().nth(actual as usize).unwrap().to_string())
                    } else {
                        TAG_UNDEFINED
                    }
                }
                _ => TAG_UNDEFINED,
            }
        }
        _ => TAG_UNDEFINED,
    }
}

/// Helper: unbox a NaN-boxed value to a String
fn unbox_to_string(val: u64) -> String {
    let v = unbox_value(val);
    format_value(&v)
}

/// Helper: box a Rust String into a NaN-boxed TAG_STRING value
fn box_string(s: String) -> u64 {
    alloc_rc_string(s)
}

/// Map method name to method ID constant
fn method_name_to_id(name: &str) -> u64 {
    match name {
        "push" => METHOD_PUSH,
        "pop" => METHOD_POP,
        "shift" => METHOD_SHIFT,
        "length" => METHOD_LENGTH,
        "indexOf" => METHOD_INDEXOF,
        "includes" => METHOD_INCLUDES,
        "slice" => METHOD_SLICE,
        "concat" => METHOD_CONCAT,
        "reverse" => METHOD_REVERSE,
        "join" => METHOD_JOIN,
        "toString" => METHOD_TOSTRING,
        "map" => METHOD_MAP,
        "filter" => METHOD_FILTER,
        "reduce" => METHOD_REDUCE,
        "forEach" => METHOD_FOREACH,
        "startsWith" => METHOD_STARTSWITH,
        "endsWith" => METHOD_ENDSWITH,
        "trim" => METHOD_TRIM,
        "toLowerCase" => METHOD_TOLOWERCASE,
        "toUpperCase" => METHOD_TOUPPERCASE,
        "split" => METHOD_SPLIT,
        "replace" => METHOD_REPLACE,
        "substring" => METHOD_SUBSTRING,
        "charAt" => METHOD_CHARAT,
        "find" => METHOD_FIND,
        "findIndex" => METHOD_FINDINDEX,
        "some" => METHOD_SOME,
        "every" => METHOD_EVERY,
        "sort" => METHOD_SORT,
        "charCodeAt" => METHOD_CHARCODEAT,
        "repeat" => METHOD_REPEAT,
        "padStart" => METHOD_PADSTART,
        "padEnd" => METHOD_PADEND,
        "at" => METHOD_AT,
        "splice" => METHOD_SPLICE,
        "flat" => METHOD_FLAT,
        _ => 0, // unknown method
    }
}

/// A closure object on the heap: function pointer + captured values
#[repr(C)]
struct ClosureObj {
    rc: u32,
    func_ptr: *const u8,
    captures: Vec<u64>,
}

/// Thread-local stack of captures for the currently executing closure.
/// Each closure call pushes its captures, GetCapture reads from the top,
/// and the call pops when done.
thread_local! {
    static CLOSURE_CAPTURES: RefCell<Vec<Vec<u64>>> = RefCell::new(Vec::new());
}

/// Create a closure: (func_ptr, cap_count, c0..c7) → NaN-boxed closure pointer
extern "C" fn rt_make_closure(
    func_ptr: u64,
    cap_count: u64,
    c0: u64,
    c1: u64,
    c2: u64,
    c3: u64,
    c4: u64,
    c5: u64,
    c6: u64,
    c7: u64,
) -> u64 {
    let args = [c0, c1, c2, c3, c4, c5, c6, c7];
    let n = cap_count as usize;
    let captures: Vec<u64> = args[..n.min(8)].to_vec();
    ALLOC_COUNT.fetch_add(1, Ordering::Relaxed);
    let obj = Box::new(ClosureObj {
        rc: 1,
        func_ptr: func_ptr as *const u8,
        captures,
    });
    let ptr = Box::into_raw(obj) as u64;
    TAG_CLOSURE | (ptr & PTR_MASK)
}

/// Get a captured value by index from the currently executing closure.
extern "C" fn rt_get_capture(index: u64) -> u64 {
    CLOSURE_CAPTURES.with(|stack| {
        let stack = stack.borrow();
        if let Some(captures) = stack.last() {
            captures
                .get(index as usize)
                .copied()
                .unwrap_or(TAG_UNDEFINED)
        } else {
            TAG_UNDEFINED
        }
    })
}

/// Call a closure value: unpack func_ptr + captures, push captures,
/// call function, pop captures. Supports up to 8 args.
/// Signature: (closure_val, argc, a0..a7) → return_value
extern "C" fn rt_call_closure(
    closure_val: u64,
    argc: u64,
    a0: u64,
    a1: u64,
    a2: u64,
    a3: u64,
    a4: u64,
    a5: u64,
    a6: u64,
    a7: u64,
) -> u64 {
    if (closure_val & TAG_TYPE_MASK) != TAG_CLOSURE {
        return TAG_UNDEFINED;
    }
    let ptr = (closure_val & PTR_MASK) as *const ClosureObj;
    if ptr.is_null() {
        return TAG_UNDEFINED;
    }
    let closure = unsafe { &*ptr };

    // Push captures onto the thread-local stack
    CLOSURE_CAPTURES.with(|stack| {
        stack.borrow_mut().push(closure.captures.clone());
    });

    // Build argument list based on argc
    let args = [a0, a1, a2, a3, a4, a5, a6, a7];
    let n = argc as usize;

    // Call the function pointer with the appropriate number of args
    let result = unsafe {
        match n {
            0 => {
                let f: extern "C" fn() -> u64 = std::mem::transmute(closure.func_ptr);
                f()
            }
            1 => {
                let f: extern "C" fn(u64) -> u64 = std::mem::transmute(closure.func_ptr);
                f(args[0])
            }
            2 => {
                let f: extern "C" fn(u64, u64) -> u64 = std::mem::transmute(closure.func_ptr);
                f(args[0], args[1])
            }
            3 => {
                let f: extern "C" fn(u64, u64, u64) -> u64 = std::mem::transmute(closure.func_ptr);
                f(args[0], args[1], args[2])
            }
            4 => {
                let f: extern "C" fn(u64, u64, u64, u64) -> u64 =
                    std::mem::transmute(closure.func_ptr);
                f(args[0], args[1], args[2], args[3])
            }
            _ => {
                let f: extern "C" fn(u64, u64, u64, u64, u64, u64, u64, u64) -> u64 =
                    std::mem::transmute(closure.func_ptr);
                f(
                    args[0], args[1], args[2], args[3], args[4], args[5], args[6], args[7],
                )
            }
        }
    };

    // Pop captures
    CLOSURE_CAPTURES.with(|stack| {
        stack.borrow_mut().pop();
    });

    result
}

// ═══════════════════════════════════════════════════════════════════════════
// Promise runtime
// ═══════════════════════════════════════════════════════════════════════════

/// Promise states
const PROMISE_PENDING: u8 = 0;
const PROMISE_FULFILLED: u8 = 1;
const PROMISE_REJECTED: u8 = 2;

/// Runtime Promise object — heap-allocated
#[repr(C)]
struct RtPromise {
    rc: u32,
    state: u8,
    value: u64, // NaN-boxed resolved value or rejection reason
    /// Pending callbacks: (onFulfilled_closure, onRejected_closure, child_promise_ptr)
    callbacks: Vec<(u64, u64, *mut RtPromise)>,
}

/// Global microtask queue: (closure_val, arg_val) pairs to invoke
static MICROTASK_QUEUE: Mutex<Vec<(u64, u64)>> = Mutex::new(Vec::new());

/// Helper: call a closure with one argument using rt_call_closure
fn invoke_closure_with_arg(closure_val: u64, arg: u64) -> u64 {
    rt_call_closure(closure_val, 1, arg, 0, 0, 0, 0, 0, 0, 0)
}

/// Helper: resolve a promise — sets state, triggers callbacks
fn resolve_promise(promise: &mut RtPromise, value: u64) {
    if promise.state != PROMISE_PENDING {
        return; // Already settled
    }
    promise.state = PROMISE_FULFILLED;
    promise.value = value;

    // Process all pending callbacks
    let callbacks = std::mem::take(&mut promise.callbacks);
    for (on_fulfilled, _on_rejected, child_ptr) in callbacks {
        if (on_fulfilled & TAG_TYPE_MASK) == TAG_CLOSURE {
            let result = invoke_closure_with_arg(on_fulfilled, value);
            if !child_ptr.is_null() {
                let child = unsafe { &mut *child_ptr };
                resolve_promise(child, result);
            }
        } else if !child_ptr.is_null() {
            // No callback — propagate value
            let child = unsafe { &mut *child_ptr };
            resolve_promise(child, value);
        }
    }
}

/// Helper: reject a promise
fn reject_promise(promise: &mut RtPromise, reason: u64) {
    if promise.state != PROMISE_PENDING {
        return;
    }
    promise.state = PROMISE_REJECTED;
    promise.value = reason;

    let callbacks = std::mem::take(&mut promise.callbacks);
    for (_on_fulfilled, on_rejected, child_ptr) in callbacks {
        if (on_rejected & TAG_TYPE_MASK) == TAG_CLOSURE {
            let result = invoke_closure_with_arg(on_rejected, reason);
            if !child_ptr.is_null() {
                let child = unsafe { &mut *child_ptr };
                resolve_promise(child, result);
            }
        } else if !child_ptr.is_null() {
            // No error handler — propagate rejection
            let child = unsafe { &mut *child_ptr };
            reject_promise(child, reason);
        }
    }
}

/// Promise.resolve(value) — creates an immediately fulfilled promise
extern "C" fn rt_promise_resolve(value: u64) -> u64 {
    ALLOC_COUNT.fetch_add(1, Ordering::Relaxed);
    let promise = Box::new(RtPromise {
        rc: 1,
        state: PROMISE_FULFILLED,
        value,
        callbacks: Vec::new(),
    });
    let ptr = Box::into_raw(promise);
    TAG_PROMISE | (ptr as u64 & PTR_MASK)
}

/// Promise.reject(reason) — creates an immediately rejected promise
extern "C" fn rt_promise_reject(reason: u64) -> u64 {
    ALLOC_COUNT.fetch_add(1, Ordering::Relaxed);
    let promise = Box::new(RtPromise {
        rc: 1,
        state: PROMISE_REJECTED,
        value: reason,
        callbacks: Vec::new(),
    });
    let ptr = Box::into_raw(promise);
    TAG_PROMISE | (ptr as u64 & PTR_MASK)
}

/// promise.then(onFulfilled) → new Promise
extern "C" fn rt_promise_then(promise_val: u64, on_fulfilled: u64) -> u64 {
    if (promise_val & TAG_TYPE_MASK) != TAG_PROMISE {
        // Not a promise — treat as resolved value, call callback immediately
        if (on_fulfilled & TAG_TYPE_MASK) == TAG_CLOSURE {
            let result = invoke_closure_with_arg(on_fulfilled, promise_val);
            return rt_promise_resolve(result);
        }
        return rt_promise_resolve(promise_val);
    }

    let ptr = (promise_val & PTR_MASK) as *mut RtPromise;
    if ptr.is_null() {
        return rt_promise_resolve(TAG_UNDEFINED);
    }
    let promise = unsafe { &mut *ptr };

    // Create child promise for chaining
    ALLOC_COUNT.fetch_add(1, Ordering::Relaxed);
    let child = Box::new(RtPromise {
        rc: 1,
        state: PROMISE_PENDING,
        value: TAG_UNDEFINED,
        callbacks: Vec::new(),
    });
    let child_ptr = Box::into_raw(child);
    let child_tagged = TAG_PROMISE | (child_ptr as u64 & PTR_MASK);

    match promise.state {
        PROMISE_FULFILLED => {
            // Already resolved — enqueue microtask
            if (on_fulfilled & TAG_TYPE_MASK) == TAG_CLOSURE {
                let result = invoke_closure_with_arg(on_fulfilled, promise.value);
                let child = unsafe { &mut *child_ptr };
                resolve_promise(child, result);
            } else {
                let child = unsafe { &mut *child_ptr };
                resolve_promise(child, promise.value);
            }
        }
        PROMISE_REJECTED => {
            // Rejected — propagate rejection to child
            let child = unsafe { &mut *child_ptr };
            reject_promise(child, promise.value);
        }
        _ => {
            // Pending — queue callback
            promise
                .callbacks
                .push((on_fulfilled, TAG_UNDEFINED, child_ptr));
        }
    }

    child_tagged
}

/// promise.catch(onRejected) → new Promise
extern "C" fn rt_promise_catch(promise_val: u64, on_rejected: u64) -> u64 {
    if (promise_val & TAG_TYPE_MASK) != TAG_PROMISE {
        return rt_promise_resolve(promise_val);
    }

    let ptr = (promise_val & PTR_MASK) as *mut RtPromise;
    if ptr.is_null() {
        return rt_promise_resolve(TAG_UNDEFINED);
    }
    let promise = unsafe { &mut *ptr };

    ALLOC_COUNT.fetch_add(1, Ordering::Relaxed);
    let child = Box::new(RtPromise {
        rc: 1,
        state: PROMISE_PENDING,
        value: TAG_UNDEFINED,
        callbacks: Vec::new(),
    });
    let child_ptr = Box::into_raw(child);
    let child_tagged = TAG_PROMISE | (child_ptr as u64 & PTR_MASK);

    match promise.state {
        PROMISE_FULFILLED => {
            let child = unsafe { &mut *child_ptr };
            resolve_promise(child, promise.value);
        }
        PROMISE_REJECTED => {
            if (on_rejected & TAG_TYPE_MASK) == TAG_CLOSURE {
                let result = invoke_closure_with_arg(on_rejected, promise.value);
                let child = unsafe { &mut *child_ptr };
                resolve_promise(child, result);
            } else {
                let child = unsafe { &mut *child_ptr };
                reject_promise(child, promise.value);
            }
        }
        _ => {
            promise
                .callbacks
                .push((TAG_UNDEFINED, on_rejected, child_ptr));
        }
    }

    child_tagged
}

/// promise.finally(onFinally) → new Promise
extern "C" fn rt_promise_finally(promise_val: u64, on_finally: u64) -> u64 {
    if (promise_val & TAG_TYPE_MASK) != TAG_PROMISE {
        if (on_finally & TAG_TYPE_MASK) == TAG_CLOSURE {
            invoke_closure_with_arg(on_finally, TAG_UNDEFINED);
        }
        return rt_promise_resolve(promise_val);
    }

    let ptr = (promise_val & PTR_MASK) as *mut RtPromise;
    if ptr.is_null() {
        return rt_promise_resolve(TAG_UNDEFINED);
    }
    let promise = unsafe { &mut *ptr };

    ALLOC_COUNT.fetch_add(1, Ordering::Relaxed);
    let child = Box::new(RtPromise {
        rc: 1,
        state: PROMISE_PENDING,
        value: TAG_UNDEFINED,
        callbacks: Vec::new(),
    });
    let child_ptr = Box::into_raw(child);
    let child_tagged = TAG_PROMISE | (child_ptr as u64 & PTR_MASK);

    if promise.state != PROMISE_PENDING {
        // Already settled — run finally callback
        if (on_finally & TAG_TYPE_MASK) == TAG_CLOSURE {
            invoke_closure_with_arg(on_finally, TAG_UNDEFINED);
        }
        let child = unsafe { &mut *child_ptr };
        if promise.state == PROMISE_FULFILLED {
            resolve_promise(child, promise.value);
        } else {
            reject_promise(child, promise.value);
        }
    } else {
        // Pending — both fulfilled and rejected run the finally callback
        promise.callbacks.push((on_finally, on_finally, child_ptr));
    }

    child_tagged
}

/// Promise.all(array) → Promise that resolves with array of results
extern "C" fn rt_promise_all(array_val: u64) -> u64 {
    if (array_val & TAG_TYPE_MASK) != TAG_ARRAY {
        return rt_promise_resolve(array_val);
    }
    let arr_ptr = (array_val & PTR_MASK) as *const RcArray;
    if arr_ptr.is_null() {
        return rt_promise_resolve(array_val);
    }
    let arr = unsafe { &*arr_ptr };
    let data = arr.data.borrow();

    // Collect resolved values
    let mut results: Vec<u64> = Vec::with_capacity(data.len());
    for &item in data.iter() {
        if (item & TAG_TYPE_MASK) == TAG_PROMISE {
            let p_ptr = (item & PTR_MASK) as *const RtPromise;
            if !p_ptr.is_null() {
                let p = unsafe { &*p_ptr };
                if p.state == PROMISE_REJECTED {
                    return rt_promise_reject(p.value);
                }
                results.push(p.value);
            } else {
                results.push(TAG_UNDEFINED);
            }
        } else {
            // Non-promise values are treated as resolved
            results.push(item);
        }
    }

    ALLOC_COUNT.fetch_add(1, Ordering::Relaxed);
    let result_arr = Box::new(RcArray {
        rc: 1,
        data: RefCell::new(results),
    });
    let result_ptr = Box::into_raw(result_arr);
    let result_tagged = TAG_ARRAY | (result_ptr as u64 & PTR_MASK);
    rt_promise_resolve(result_tagged)
}

/// Thread-local for passing promise pointer to resolve/reject trampolines
thread_local! {
    static PROMISE_CTOR_PTR: Cell<*mut RtPromise> = Cell::new(std::ptr::null_mut());
}

/// Trampoline: called by executor as `resolve(value)` — resolves the promise being constructed
extern "C" fn _promise_resolve_trampoline(value: u64) -> u64 {
    PROMISE_CTOR_PTR.with(|cell| {
        let ptr = cell.get();
        if !ptr.is_null() {
            let promise = unsafe { &mut *ptr };
            resolve_promise(promise, value);
        }
    });
    TAG_UNDEFINED
}

/// Trampoline: called by executor as `reject(reason)` — rejects the promise being constructed
extern "C" fn _promise_reject_trampoline(reason: u64) -> u64 {
    PROMISE_CTOR_PTR.with(|cell| {
        let ptr = cell.get();
        if !ptr.is_null() {
            let promise = unsafe { &mut *ptr };
            reject_promise(promise, reason);
        }
    });
    TAG_UNDEFINED
}

/// new Promise(executor) — creates a promise and calls executor(resolve, reject) synchronously
extern "C" fn rt_promise_new(executor: u64) -> u64 {
    ALLOC_COUNT.fetch_add(1, Ordering::Relaxed);
    let promise = Box::new(RtPromise {
        rc: 1,
        state: PROMISE_PENDING,
        value: TAG_UNDEFINED,
        callbacks: Vec::new(),
    });
    let promise_ptr = Box::into_raw(promise);
    let promise_tagged = TAG_PROMISE | (promise_ptr as u64 & PTR_MASK);

    // Set the thread-local so trampolines can find this promise
    PROMISE_CTOR_PTR.with(|cell| {
        cell.set(promise_ptr);
    });

    // Create resolve closure: wraps _promise_resolve_trampoline
    let resolve_closure = rt_make_closure(
        _promise_resolve_trampoline as *const u8 as u64,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
    );

    // Create reject closure: wraps _promise_reject_trampoline
    let reject_closure = rt_make_closure(
        _promise_reject_trampoline as *const u8 as u64,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
    );

    // Call executor(resolve, reject) synchronously
    if (executor & TAG_TYPE_MASK) == TAG_CLOSURE {
        rt_call_closure(
            executor,
            2,
            resolve_closure,
            reject_closure,
            0,
            0,
            0,
            0,
            0,
            0,
        );
    }

    // Clear thread-local
    PROMISE_CTOR_PTR.with(|cell| {
        cell.set(std::ptr::null_mut());
    });

    promise_tagged
}

/// Promise.race(array) → Promise that settles with the first settled value
extern "C" fn rt_promise_race(array_val: u64) -> u64 {
    if (array_val & TAG_TYPE_MASK) != TAG_ARRAY {
        return rt_promise_resolve(array_val);
    }
    let arr_ptr = (array_val & PTR_MASK) as *const RcArray;
    if arr_ptr.is_null() {
        return rt_promise_resolve(array_val);
    }
    let arr = unsafe { &*arr_ptr };
    let data = arr.data.borrow();

    for &item in data.iter() {
        if (item & TAG_TYPE_MASK) == TAG_PROMISE {
            let p_ptr = (item & PTR_MASK) as *const RtPromise;
            if !p_ptr.is_null() {
                let p = unsafe { &*p_ptr };
                if p.state == PROMISE_FULFILLED {
                    return rt_promise_resolve(p.value);
                } else if p.state == PROMISE_REJECTED {
                    return rt_promise_reject(p.value);
                }
            }
        } else {
            return rt_promise_resolve(item);
        }
    }

    rt_promise_resolve(TAG_UNDEFINED)
}

/// Promise.allSettled(array) → Promise with array of {status, value/reason} objects
extern "C" fn rt_promise_all_settled(array_val: u64) -> u64 {
    if (array_val & TAG_TYPE_MASK) != TAG_ARRAY {
        return rt_promise_resolve(array_val);
    }
    let arr_ptr = (array_val & PTR_MASK) as *const RcArray;
    if arr_ptr.is_null() {
        return rt_promise_resolve(array_val);
    }
    let arr = unsafe { &*arr_ptr };
    let data = arr.data.borrow();

    let mut results: Vec<u64> = Vec::with_capacity(data.len());
    for &item in data.iter() {
        if (item & TAG_TYPE_MASK) == TAG_PROMISE {
            let p_ptr = (item & PTR_MASK) as *const RtPromise;
            if !p_ptr.is_null() {
                let p = unsafe { &*p_ptr };
                let obj_val = rt_new_object();
                let (status_str, val_key, val_val) = if p.state == PROMISE_REJECTED {
                    ("rejected", "reason", p.value)
                } else {
                    ("fulfilled", "value", p.value)
                };
                rt_set_field(
                    obj_val,
                    "status".as_ptr() as u64,
                    6,
                    box_string(status_str.to_string()),
                );
                rt_set_field(
                    obj_val,
                    val_key.as_ptr() as u64,
                    val_key.len() as u64,
                    val_val,
                );
                results.push(obj_val);
            } else {
                results.push(TAG_UNDEFINED);
            }
        } else {
            let obj_val = rt_new_object();
            rt_set_field(
                obj_val,
                "status".as_ptr() as u64,
                6,
                box_string("fulfilled".to_string()),
            );
            rt_set_field(obj_val, "value".as_ptr() as u64, 5, item);
            results.push(obj_val);
        }
    }

    ALLOC_COUNT.fetch_add(1, Ordering::Relaxed);
    let result_arr = Box::new(RcArray {
        rc: 1,
        data: RefCell::new(results),
    });
    let result_ptr = Box::into_raw(result_arr);
    let result_tagged = TAG_ARRAY | (result_ptr as u64 & PTR_MASK);
    rt_promise_resolve(result_tagged)
}

/// Drain the microtask queue — called at end of main
extern "C" fn rt_drain_microtasks() -> u64 {
    // For synchronous promises, callbacks are invoked immediately
    // in then/catch/finally. This is a no-op safety net.
    if let Ok(mut queue) = MICROTASK_QUEUE.lock() {
        while let Some((closure_val, arg_val)) = queue.pop() {
            if (closure_val & TAG_TYPE_MASK) == TAG_CLOSURE {
                invoke_closure_with_arg(closure_val, arg_val);
            }
        }
    }
    TAG_UNDEFINED
}

/// Await expression: extract resolved value from a promise, or pass through non-promises
extern "C" fn rt_await(val: u64) -> u64 {
    if (val & TAG_TYPE_MASK) == TAG_PROMISE {
        let ptr = (val & PTR_MASK) as *const RtPromise;
        if !ptr.is_null() {
            let promise = unsafe { &*ptr };
            if promise.state == PROMISE_FULFILLED {
                return promise.value;
            } else if promise.state == PROMISE_REJECTED {
                return promise.value;
            }
            return TAG_UNDEFINED;
        }
    }
    val
}

// ═══════════════════════════════════════════════════════════════════════════
// Math builtins (runtime helpers for operations without Cranelift intrinsics)
// ═══════════════════════════════════════════════════════════════════════════

/// Math.pow(base, exp) — both args and result are NaN-boxed f64
extern "C" fn rt_math_pow(base: u64, exp: u64) -> u64 {
    let b = f64::from_bits(base);
    let e = f64::from_bits(exp);
    let result = b.powf(e);
    result.to_bits()
}

/// Math.random() — returns a NaN-boxed f64 in [0, 1)
extern "C" fn rt_math_random() -> u64 {
    use std::time::SystemTime;
    thread_local! {
        static SEED: RefCell<u64> = RefCell::new(
            SystemTime::now()
                .duration_since(SystemTime::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos() as u64
        );
    }
    SEED.with(|s| {
        let mut val = *s.borrow();
        // xorshift64
        val ^= val << 13;
        val ^= val >> 7;
        val ^= val << 17;
        *s.borrow_mut() = val;
        let r = (val as f64) / (u64::MAX as f64);
        r.to_bits()
    })
}

// ═══════════════════════════════════════════════════════════════════════════
// Event loop: setTimeout / setInterval / clearTimeout / clearInterval
// ═══════════════════════════════════════════════════════════════════════════

use std::time::Instant;

struct Timer {
    id: u64,
    callback: u64, // closure value (NaN-boxed)
    delay_ms: f64,
    is_interval: bool,
    cancelled: bool,
    scheduled_at: Instant,
}

static NEXT_TIMER_ID: AtomicU64 = AtomicU64::new(1);
static TIMER_QUEUE: Mutex<Vec<Timer>> = Mutex::new(Vec::new());

/// setTimeout(callback, delayMs) → timerId
extern "C" fn rt_set_timeout(callback: u64, delay: u64) -> u64 {
    let delay_ms = f64::from_bits(delay);
    let id = NEXT_TIMER_ID.fetch_add(1, Ordering::Relaxed);
    if let Ok(mut queue) = TIMER_QUEUE.lock() {
        queue.push(Timer {
            id,
            callback,
            delay_ms,
            is_interval: false,
            cancelled: false,
            scheduled_at: Instant::now(),
        });
    }
    // Return timer ID as f64
    (id as f64).to_bits()
}

/// setInterval(callback, delayMs) → timerId
extern "C" fn rt_set_interval(callback: u64, delay: u64) -> u64 {
    let delay_ms = f64::from_bits(delay);
    let id = NEXT_TIMER_ID.fetch_add(1, Ordering::Relaxed);
    if let Ok(mut queue) = TIMER_QUEUE.lock() {
        queue.push(Timer {
            id,
            callback,
            delay_ms,
            is_interval: true,
            cancelled: false,
            scheduled_at: Instant::now(),
        });
    }
    (id as f64).to_bits()
}

/// clearTimeout(id)
extern "C" fn rt_clear_timeout(id_val: u64) -> u64 {
    let id = f64::from_bits(id_val) as u64;
    if let Ok(mut queue) = TIMER_QUEUE.lock() {
        for timer in queue.iter_mut() {
            if timer.id == id {
                timer.cancelled = true;
            }
        }
    }
    TAG_UNDEFINED
}

/// clearInterval(id) — same implementation as clearTimeout
extern "C" fn rt_clear_interval(id_val: u64) -> u64 {
    rt_clear_timeout(id_val)
}

/// Run the event loop: process timers and microtasks until nothing is pending.
extern "C" fn rt_run_event_loop() -> u64 {
    use std::thread;
    use std::time::Duration;

    loop {
        // 1. Drain microtasks first
        rt_drain_microtasks();

        // 2. Check for ready timers
        let mut ready_callbacks: Vec<u64> = Vec::new();
        let mut has_pending = false;

        if let Ok(mut queue) = TIMER_QUEUE.lock() {
            // Remove cancelled timers
            queue.retain(|t| !t.cancelled);

            let now = Instant::now();
            let mut reschedule: Vec<Timer> = Vec::new();

            let mut i = 0;
            while i < queue.len() {
                let elapsed = now.duration_since(queue[i].scheduled_at).as_millis() as f64;
                if elapsed >= queue[i].delay_ms {
                    let timer = queue.remove(i);
                    ready_callbacks.push(timer.callback);
                    // Reschedule intervals
                    if timer.is_interval {
                        reschedule.push(Timer {
                            id: timer.id,
                            callback: timer.callback,
                            delay_ms: timer.delay_ms,
                            is_interval: true,
                            cancelled: false,
                            scheduled_at: now,
                        });
                    }
                } else {
                    i += 1;
                }
            }

            queue.extend(reschedule);
            has_pending = !queue.is_empty();
        }

        // 3. Execute ready callbacks
        for cb in ready_callbacks {
            if (cb & TAG_TYPE_MASK) == TAG_CLOSURE {
                invoke_closure_with_arg(cb, TAG_UNDEFINED);
            }
        }

        // 4. Drain microtasks that callbacks may have enqueued
        rt_drain_microtasks();

        // 5. If no more timers pending, we're done
        if !has_pending {
            break;
        }

        // 6. Sleep briefly to avoid busy-wait
        thread::sleep(Duration::from_millis(1));
    }
    TAG_UNDEFINED
}

// ═══════════════════════════════════════════════════════════════════════════
// RegExp support
// ═══════════════════════════════════════════════════════════════════════════

struct RcRegex {
    rc: usize,
    regex: regex::Regex,
    source: String,
    flags: String,
}

/// Create a new RegExp: rt_regex_new(pattern: string, flags: string) → regex handle
extern "C" fn rt_regex_new(pattern: u64, flags_val: u64) -> u64 {
    let pat = if (pattern & TAG_TYPE_MASK) == TAG_STRING {
        let ptr = (pattern & PTR_MASK) as *const RcString;
        if ptr.is_null() {
            return TAG_NULL;
        }
        unsafe { &*ptr }.data.clone()
    } else {
        String::new()
    };

    let flags_str = if (flags_val & TAG_TYPE_MASK) == TAG_STRING {
        let ptr = (flags_val & PTR_MASK) as *const RcString;
        if ptr.is_null() {
            String::new()
        } else {
            unsafe { &*ptr }.data.clone()
        }
    } else {
        String::new()
    };

    // Convert JS flags to Rust regex syntax
    let mut regex_pat = String::new();
    if flags_str.contains('i') {
        regex_pat.push_str("(?i)");
    }
    if flags_str.contains('s') {
        regex_pat.push_str("(?s)");
    }
    if flags_str.contains('m') {
        regex_pat.push_str("(?m)");
    }
    regex_pat.push_str(&pat);

    match regex::Regex::new(&regex_pat) {
        Ok(re) => {
            ALLOC_COUNT.fetch_add(1, Ordering::Relaxed);
            let obj = Box::new(RcRegex {
                rc: 1,
                regex: re,
                source: pat,
                flags: flags_str,
            });
            let ptr = Box::into_raw(obj) as u64;
            TAG_REGEX | (ptr & PTR_MASK)
        }
        Err(_) => TAG_NULL,
    }
}

/// RegExp.test(string) → boolean
extern "C" fn rt_regex_test(regex_val: u64, str_val: u64) -> u64 {
    if (regex_val & TAG_TYPE_MASK) != TAG_REGEX {
        return TAG_FALSE;
    }
    let re_ptr = (regex_val & PTR_MASK) as *const RcRegex;
    if re_ptr.is_null() {
        return TAG_FALSE;
    }
    let re = unsafe { &*re_ptr };

    let s = if (str_val & TAG_TYPE_MASK) == TAG_STRING {
        let ptr = (str_val & PTR_MASK) as *const RcString;
        if ptr.is_null() {
            return TAG_FALSE;
        }
        unsafe { &*ptr }.data.as_str()
    } else {
        return TAG_FALSE;
    };

    if re.regex.is_match(s) {
        TAG_TRUE
    } else {
        TAG_FALSE
    }
}

/// RegExp.exec(string) → array of matches or null
extern "C" fn rt_regex_exec(regex_val: u64, str_val: u64) -> u64 {
    if (regex_val & TAG_TYPE_MASK) != TAG_REGEX {
        return TAG_NULL;
    }
    let re_ptr = (regex_val & PTR_MASK) as *const RcRegex;
    if re_ptr.is_null() {
        return TAG_NULL;
    }
    let re = unsafe { &*re_ptr };

    let s = if (str_val & TAG_TYPE_MASK) == TAG_STRING {
        let ptr = (str_val & PTR_MASK) as *const RcString;
        if ptr.is_null() {
            return TAG_NULL;
        }
        unsafe { &*ptr }.data.clone()
    } else {
        return TAG_NULL;
    };

    match re.regex.captures(&s) {
        Some(caps) => {
            let mut results = Vec::new();
            for i in 0..caps.len() {
                match caps.get(i) {
                    Some(m) => results.push(box_string(m.as_str().to_string())),
                    None => results.push(TAG_UNDEFINED),
                }
            }
            // Create array from matches
            let arr = Box::new(RcArray {
                rc: 1,
                data: RefCell::new(results),
            });
            ALLOC_COUNT.fetch_add(1, Ordering::Relaxed);
            let ptr = Box::into_raw(arr) as u64;
            TAG_ARRAY | (ptr & PTR_MASK)
        }
        None => TAG_NULL,
    }
}

// ═══════════════════════════════════════════════════════════════════════════
// Value equality helper for Map/Set key comparisons
// ═══════════════════════════════════════════════════════════════════════════

/// Compare two NaN-boxed values for equality, with string content comparison.
/// For string values, dereferences the heap pointers and compares the actual
/// string data. For all other types, does raw u64 bit comparison.
fn values_equal(a: u64, b: u64) -> bool {
    if a == b {
        return true;
    }
    let tag_a = a & TAG_TYPE_MASK;
    let tag_b = b & TAG_TYPE_MASK;
    if tag_a == TAG_STRING && tag_b == TAG_STRING {
        let ptr_a = (a & PTR_MASK) as *const RcString;
        let ptr_b = (b & PTR_MASK) as *const RcString;
        if !ptr_a.is_null() && !ptr_b.is_null() {
            let s_a = unsafe { &*ptr_a };
            let s_b = unsafe { &*ptr_b };
            return s_a.data == s_b.data;
        }
    }
    false
}

// ═══════════════════════════════════════════════════════════════════════════
// Map support
// ═══════════════════════════════════════════════════════════════════════════

struct RcMap {
    rc: usize,
    data: RefCell<Vec<(u64, u64)>>, // ordered key-value pairs (preserves insertion order)
}

/// Create a new Map
extern "C" fn rt_map_new() -> u64 {
    ALLOC_COUNT.fetch_add(1, Ordering::Relaxed);
    let m = Box::new(RcMap {
        rc: 1,
        data: RefCell::new(Vec::new()),
    });
    let ptr = Box::into_raw(m) as u64;
    TAG_MAP | (ptr & PTR_MASK)
}

/// Map.set(key, value) → returns the Map
extern "C" fn rt_map_set(map_val: u64, key: u64, value: u64) -> u64 {
    if (map_val & TAG_TYPE_MASK) != TAG_MAP {
        return map_val;
    }
    let ptr = (map_val & PTR_MASK) as *const RcMap;
    if ptr.is_null() {
        return map_val;
    }
    let m = unsafe { &*ptr };
    let mut data = m.data.borrow_mut();
    // Update existing key or insert new
    for entry in data.iter_mut() {
        if values_equal(entry.0, key) {
            entry.1 = value;
            return map_val;
        }
    }
    data.push((key, value));
    map_val
}

/// Map.get(key) → value or undefined
extern "C" fn rt_map_get(map_val: u64, key: u64) -> u64 {
    if (map_val & TAG_TYPE_MASK) != TAG_MAP {
        return TAG_UNDEFINED;
    }
    let ptr = (map_val & PTR_MASK) as *const RcMap;
    if ptr.is_null() {
        return TAG_UNDEFINED;
    }
    let m = unsafe { &*ptr };
    let data = m.data.borrow();
    for entry in data.iter() {
        if values_equal(entry.0, key) {
            return entry.1;
        }
    }
    TAG_UNDEFINED
}

/// Map/Set .has(key) → boolean (handles both Map and Set values)
extern "C" fn rt_map_has(map_val: u64, key: u64) -> u64 {
    if (map_val & TAG_TYPE_MASK) == TAG_MAP {
        let ptr = (map_val & PTR_MASK) as *const RcMap;
        if !ptr.is_null() {
            let m = unsafe { &*ptr };
            let data = m.data.borrow();
            for entry in data.iter() {
                if values_equal(entry.0, key) {
                    return TAG_TRUE;
                }
            }
        }
        return TAG_FALSE;
    }
    if (map_val & TAG_TYPE_MASK) == TAG_SET {
        return rt_set_has(map_val, key);
    }
    TAG_FALSE
}

/// Map/Set .delete(key) → boolean (handles both Map and Set values)
extern "C" fn rt_map_delete(map_val: u64, key: u64) -> u64 {
    if (map_val & TAG_TYPE_MASK) == TAG_MAP {
        let ptr = (map_val & PTR_MASK) as *const RcMap;
        if !ptr.is_null() {
            let m = unsafe { &*ptr };
            let mut data = m.data.borrow_mut();
            let len_before = data.len();
            data.retain(|entry| !values_equal(entry.0, key));
            return if data.len() < len_before {
                TAG_TRUE
            } else {
                TAG_FALSE
            };
        }
        return TAG_FALSE;
    }
    if (map_val & TAG_TYPE_MASK) == TAG_SET {
        return rt_set_delete(map_val, key);
    }
    TAG_FALSE
}

/// Map/Set .size → number (handles both)
extern "C" fn rt_map_size(map_val: u64) -> u64 {
    if (map_val & TAG_TYPE_MASK) == TAG_MAP {
        let ptr = (map_val & PTR_MASK) as *const RcMap;
        if !ptr.is_null() {
            let m = unsafe { &*ptr };
            let data = m.data.borrow();
            return (data.len() as f64).to_bits();
        }
        return 0f64.to_bits();
    }
    if (map_val & TAG_TYPE_MASK) == TAG_SET {
        return rt_set_size(map_val);
    }
    0f64.to_bits()
}

/// Map/Set .clear() (handles both)
extern "C" fn rt_map_clear(map_val: u64) -> u64 {
    if (map_val & TAG_TYPE_MASK) == TAG_MAP {
        let ptr = (map_val & PTR_MASK) as *const RcMap;
        if !ptr.is_null() {
            let m = unsafe { &*ptr };
            m.data.borrow_mut().clear();
        }
    } else if (map_val & TAG_TYPE_MASK) == TAG_SET {
        rt_set_clear(map_val);
    }
    TAG_UNDEFINED
}

// ═══════════════════════════════════════════════════════════════════════════
// Set support
// ═══════════════════════════════════════════════════════════════════════════

struct RcSet {
    rc: usize,
    data: RefCell<Vec<u64>>, // ordered unique values
}

/// Create a new Set
extern "C" fn rt_set_new() -> u64 {
    ALLOC_COUNT.fetch_add(1, Ordering::Relaxed);
    let s = Box::new(RcSet {
        rc: 1,
        data: RefCell::new(Vec::new()),
    });
    let ptr = Box::into_raw(s) as u64;
    TAG_SET | (ptr & PTR_MASK)
}

/// Set.add(value) → returns the Set
extern "C" fn rt_set_add(set_val: u64, value: u64) -> u64 {
    if (set_val & TAG_TYPE_MASK) != TAG_SET {
        return set_val;
    }
    let ptr = (set_val & PTR_MASK) as *const RcSet;
    if ptr.is_null() {
        return set_val;
    }
    let s = unsafe { &*ptr };
    let mut data = s.data.borrow_mut();
    // Only add if not already present
    if !data.iter().any(|v| values_equal(*v, value)) {
        data.push(value);
    }
    set_val
}

/// Set.has(value) → boolean
extern "C" fn rt_set_has(set_val: u64, value: u64) -> u64 {
    if (set_val & TAG_TYPE_MASK) != TAG_SET {
        return TAG_FALSE;
    }
    let ptr = (set_val & PTR_MASK) as *const RcSet;
    if ptr.is_null() {
        return TAG_FALSE;
    }
    let s = unsafe { &*ptr };
    let data = s.data.borrow();
    if data.iter().any(|v| values_equal(*v, value)) {
        TAG_TRUE
    } else {
        TAG_FALSE
    }
}

/// Set.delete(value) → boolean
extern "C" fn rt_set_delete(set_val: u64, value: u64) -> u64 {
    if (set_val & TAG_TYPE_MASK) != TAG_SET {
        return TAG_FALSE;
    }
    let ptr = (set_val & PTR_MASK) as *const RcSet;
    if ptr.is_null() {
        return TAG_FALSE;
    }
    let s = unsafe { &*ptr };
    let mut data = s.data.borrow_mut();
    let len_before = data.len();
    data.retain(|v| !values_equal(*v, value));
    if data.len() < len_before {
        TAG_TRUE
    } else {
        TAG_FALSE
    }
}

/// Set.size → number
extern "C" fn rt_set_size(set_val: u64) -> u64 {
    if (set_val & TAG_TYPE_MASK) != TAG_SET {
        return 0f64.to_bits();
    }
    let ptr = (set_val & PTR_MASK) as *const RcSet;
    if ptr.is_null() {
        return 0f64.to_bits();
    }
    let s = unsafe { &*ptr };
    let data = s.data.borrow();
    (data.len() as f64).to_bits()
}

/// Set.clear()
extern "C" fn rt_set_clear(set_val: u64) -> u64 {
    if (set_val & TAG_TYPE_MASK) == TAG_SET {
        let ptr = (set_val & PTR_MASK) as *const RcSet;
        if !ptr.is_null() {
            let s = unsafe { &*ptr };
            s.data.borrow_mut().clear();
        }
    }
    TAG_UNDEFINED
}

fn box_value(v: &Value) -> u64 {
    match v {
        Value::Number(n) => n.to_bits(),
        Value::Str(s) => box_string((**s).clone()),
        Value::Bool(true) => TAG_TRUE,
        Value::Bool(false) => TAG_FALSE,
        Value::Null => TAG_NULL,
        Value::Undefined => TAG_UNDEFINED,
        _ => TAG_NULL,
    }
}

fn unbox_value(v: u64) -> Value {
    if v == TAG_NULL {
        return Value::Null;
    }
    if v == TAG_UNDEFINED {
        return Value::Undefined;
    }
    if v == TAG_TRUE {
        return Value::Bool(true);
    }
    if v == TAG_FALSE {
        return Value::Bool(false);
    }
    // Check if it's a tagged pointer (string)
    if (v & TAG_TYPE_MASK) == TAG_STRING {
        let ptr = (v & PTR_MASK) as *const RcString;
        if !ptr.is_null() {
            let s = unsafe { &*ptr };
            return Value::Str(Rc::new(s.data.clone()));
        }
        return Value::Null;
    }
    // Object pointer → format as [object]
    if (v & TAG_TYPE_MASK) == TAG_OBJECT {
        let ptr = (v & PTR_MASK) as *const HeapObject;
        if !ptr.is_null() {
            let map = unsafe { (*ptr).borrow() };
            let fields: Vec<String> = map
                .iter()
                .map(|(k, v)| format!("{}: {}", k, format_value(&unbox_value(*v))))
                .collect();
            return Value::Str(Rc::new(format!("{{ {} }}", fields.join(", "))));
        }
        return Value::Null;
    }
    // Array pointer
    if (v & TAG_TYPE_MASK) == TAG_ARRAY {
        let ptr = (v & PTR_MASK) as *const HeapArray;
        if !ptr.is_null() {
            let arr = unsafe { (*ptr).borrow() };
            let elems: Vec<String> = arr.iter().map(|v| format_value(&unbox_value(*v))).collect();
            return Value::Str(Rc::new(format!("[{}]", elems.join(", "))));
        }
        return Value::Null;
    }
    // Otherwise it's a raw f64
    Value::Number(f64::from_bits(v))
}

fn format_value(v: &Value) -> String {
    match v {
        Value::Number(n) => {
            if *n == (*n as i64 as f64) && n.is_finite() {
                format!("{}", *n as i64)
            } else {
                format!("{}", n)
            }
        }
        Value::Str(s) => (**s).clone(),
        Value::Bool(b) => b.to_string(),
        Value::Null => "null".to_string(),
        Value::Undefined => "undefined".to_string(),
        _ => format!("{:?}", v),
    }
}

// ═══════════════════════════════════════════════════════════════════════════
// Native Compiler
// ═══════════════════════════════════════════════════════════════════════════

pub struct NativeCompiler {
    module: JITModule,
    rt_console_log: FuncId,
    rt_str_concat: FuncId,
    rt_typeof: FuncId,
    rt_new_object: FuncId,
    rt_set_field: FuncId,
    rt_get_field: FuncId,
    rt_new_array: FuncId,
    rt_get_index: FuncId,
    rt_make_closure: FuncId,
    rt_get_capture: FuncId,
    rt_call_closure: FuncId,
    rt_math_pow: FuncId,
    rt_math_random: FuncId,
    rt_call_method: FuncId,
    rt_object_keys: FuncId,
    rt_object_values: FuncId,
    rt_object_entries: FuncId,
    rt_object_assign: FuncId,
    rt_json_stringify: FuncId,
    rt_json_parse: FuncId,
    rt_array_is_array: FuncId,
    rt_date_now: FuncId,
    rt_number_parse_int: FuncId,
    rt_number_parse_float: FuncId,
    rt_number_is_nan: FuncId,
    rt_number_is_finite: FuncId,
    rt_string_from_char_code: FuncId,
    rt_array_from: FuncId,
    rt_promise_resolve: FuncId,
    rt_promise_reject: FuncId,
    rt_promise_then: FuncId,
    rt_promise_catch: FuncId,
    rt_promise_finally: FuncId,
    rt_promise_all: FuncId,
    rt_promise_new: FuncId,
    rt_promise_race: FuncId,
    rt_promise_all_settled: FuncId,
    rt_drain_microtasks: FuncId,
    rt_await: FuncId,
    rt_set_timeout: FuncId,
    rt_set_interval: FuncId,
    rt_clear_timeout: FuncId,
    rt_clear_interval: FuncId,
    rt_run_event_loop: FuncId,
    rt_regex_new: FuncId,
    rt_regex_test: FuncId,
    rt_regex_exec: FuncId,
    rt_map_new: FuncId,
    rt_map_set: FuncId,
    rt_map_get: FuncId,
    rt_map_has: FuncId,
    rt_map_delete: FuncId,
    rt_map_size: FuncId,
    rt_map_clear: FuncId,
    rt_set_new: FuncId,
    rt_set_add: FuncId,
    rt_set_has: FuncId,
    rt_set_delete: FuncId,
    rt_set_size: FuncId,
    rt_set_clear: FuncId,
    rt_date_new: FuncId,
    rt_date_get_time: FuncId,
    rt_date_get_full_year: FuncId,
    rt_date_get_month: FuncId,
    rt_date_get_date: FuncId,
    rt_date_get_hours: FuncId,
    rt_date_get_minutes: FuncId,
    rt_date_get_seconds: FuncId,
    rt_date_to_iso_string: FuncId,
    /// String constants interned for the module lifetime
    string_pool: Vec<Box<RcString>>,
}

/// Result of native compilation
pub struct CompiledModule {
    _module: JITModule,
    entry_ptr: *const u8,
    /// Keep interned strings alive for the lifetime of the compiled code
    _string_pool: Vec<Box<RcString>>,
}

impl CompiledModule {
    pub fn execute(&self) {
        let func: fn() = unsafe { std::mem::transmute(self.entry_ptr) };
        func();
    }
}

impl NativeCompiler {
    pub fn new() -> Result<Self> {
        let mut flag_builder = settings::builder();
        flag_builder.set("use_colocated_libcalls", "false").unwrap();
        flag_builder.set("is_pic", "false").unwrap();
        flag_builder.set("opt_level", "speed").unwrap();

        let isa_builder = cranelift_native::builder().map_err(|e| anyhow!("{}", e))?;
        let isa = isa_builder.finish(settings::Flags::new(flag_builder))?;

        let mut builder = JITBuilder::with_isa(isa, default_libcall_names());

        // Register runtime helper symbols
        builder.symbol("rt_print", rt_print as *const u8);
        builder.symbol("rt_console_log", rt_console_log as *const u8);
        builder.symbol("rt_str_concat", rt_str_concat as *const u8);
        builder.symbol("rt_typeof", rt_typeof as *const u8);
        builder.symbol("rt_new_object", rt_new_object as *const u8);
        builder.symbol("rt_set_field", rt_set_field as *const u8);
        builder.symbol("rt_get_field", rt_get_field as *const u8);
        builder.symbol("rt_new_array", rt_new_array as *const u8);
        builder.symbol("rt_get_index", rt_get_index as *const u8);
        builder.symbol("rt_make_closure", rt_make_closure as *const u8);
        builder.symbol("rt_get_capture", rt_get_capture as *const u8);
        builder.symbol("rt_call_closure", rt_call_closure as *const u8);
        builder.symbol("rt_math_pow", rt_math_pow as *const u8);
        builder.symbol("rt_math_random", rt_math_random as *const u8);
        builder.symbol("rt_call_method", rt_call_method as *const u8);
        builder.symbol("rt_object_keys", rt_object_keys as *const u8);
        builder.symbol("rt_object_values", rt_object_values as *const u8);
        builder.symbol("rt_object_entries", rt_object_entries as *const u8);
        builder.symbol("rt_object_assign", rt_object_assign as *const u8);
        builder.symbol("rt_json_stringify", rt_json_stringify as *const u8);
        builder.symbol("rt_json_parse", rt_json_parse as *const u8);
        builder.symbol("rt_array_is_array", rt_array_is_array as *const u8);
        builder.symbol("rt_date_now", rt_date_now as *const u8);
        builder.symbol("rt_number_parse_int", rt_number_parse_int as *const u8);
        builder.symbol("rt_number_parse_float", rt_number_parse_float as *const u8);
        builder.symbol("rt_number_is_nan", rt_number_is_nan as *const u8);
        builder.symbol("rt_number_is_finite", rt_number_is_finite as *const u8);
        builder.symbol(
            "rt_string_from_char_code",
            rt_string_from_char_code as *const u8,
        );
        builder.symbol("rt_array_from", rt_array_from as *const u8);
        builder.symbol("rt_promise_resolve", rt_promise_resolve as *const u8);
        builder.symbol("rt_promise_reject", rt_promise_reject as *const u8);
        builder.symbol("rt_promise_then", rt_promise_then as *const u8);
        builder.symbol("rt_promise_catch", rt_promise_catch as *const u8);
        builder.symbol("rt_promise_finally", rt_promise_finally as *const u8);
        builder.symbol("rt_promise_all", rt_promise_all as *const u8);
        builder.symbol("rt_promise_new", rt_promise_new as *const u8);
        builder.symbol("rt_promise_race", rt_promise_race as *const u8);
        builder.symbol(
            "rt_promise_all_settled",
            rt_promise_all_settled as *const u8,
        );
        builder.symbol("rt_drain_microtasks", rt_drain_microtasks as *const u8);
        builder.symbol("rt_await", rt_await as *const u8);
        builder.symbol("rt_set_timeout", rt_set_timeout as *const u8);
        builder.symbol("rt_set_interval", rt_set_interval as *const u8);
        builder.symbol("rt_clear_timeout", rt_clear_timeout as *const u8);
        builder.symbol("rt_clear_interval", rt_clear_interval as *const u8);
        builder.symbol("rt_run_event_loop", rt_run_event_loop as *const u8);
        builder.symbol("rt_regex_new", rt_regex_new as *const u8);
        builder.symbol("rt_regex_test", rt_regex_test as *const u8);
        builder.symbol("rt_regex_exec", rt_regex_exec as *const u8);
        builder.symbol("rt_map_new", rt_map_new as *const u8);
        builder.symbol("rt_map_set", rt_map_set as *const u8);
        builder.symbol("rt_map_get", rt_map_get as *const u8);
        builder.symbol("rt_map_has", rt_map_has as *const u8);
        builder.symbol("rt_map_delete", rt_map_delete as *const u8);
        builder.symbol("rt_map_size", rt_map_size as *const u8);
        builder.symbol("rt_map_clear", rt_map_clear as *const u8);
        builder.symbol("rt_set_new", rt_set_new as *const u8);
        builder.symbol("rt_set_add", rt_set_add as *const u8);
        builder.symbol("rt_set_has", rt_set_has as *const u8);
        builder.symbol("rt_set_delete", rt_set_delete as *const u8);
        builder.symbol("rt_set_size", rt_set_size as *const u8);
        builder.symbol("rt_set_clear", rt_set_clear as *const u8);
        builder.symbol("rt_date_new", rt_date_new as *const u8);
        builder.symbol("rt_date_get_time", rt_date_get_time as *const u8);
        builder.symbol("rt_date_get_full_year", rt_date_get_full_year as *const u8);
        builder.symbol("rt_date_get_month", rt_date_get_month as *const u8);
        builder.symbol("rt_date_get_date", rt_date_get_date as *const u8);
        builder.symbol("rt_date_get_hours", rt_date_get_hours as *const u8);
        builder.symbol("rt_date_get_minutes", rt_date_get_minutes as *const u8);
        builder.symbol("rt_date_get_seconds", rt_date_get_seconds as *const u8);
        builder.symbol("rt_date_to_iso_string", rt_date_to_iso_string as *const u8);

        let mut module = JITModule::new(builder);

        // Declare: rt_console_log(argc: i64, a0..a6: i64)
        let mut sig = module.make_signature();
        for _ in 0..8 {
            sig.params.push(AbiParam::new(types::I64));
        }
        let rt_console_log = module.declare_function("rt_console_log", Linkage::Import, &sig)?;

        // Declare: rt_str_concat(a: i64, b: i64) -> i64
        let mut sig = module.make_signature();
        sig.params.push(AbiParam::new(types::I64));
        sig.params.push(AbiParam::new(types::I64));
        sig.returns.push(AbiParam::new(types::I64));
        let rt_str_concat = module.declare_function("rt_str_concat", Linkage::Import, &sig)?;

        // Declare: rt_typeof(val: i64) -> i64
        let mut sig = module.make_signature();
        sig.params.push(AbiParam::new(types::I64));
        sig.returns.push(AbiParam::new(types::I64));
        let rt_typeof = module.declare_function("rt_typeof", Linkage::Import, &sig)?;

        // Declare: rt_new_object() -> i64
        let mut sig = module.make_signature();
        sig.returns.push(AbiParam::new(types::I64));
        let rt_new_object = module.declare_function("rt_new_object", Linkage::Import, &sig)?;

        // Declare: rt_set_field(obj: i64, field_ptr: i64, field_len: i64, value: i64)
        let mut sig = module.make_signature();
        for _ in 0..4 {
            sig.params.push(AbiParam::new(types::I64));
        }
        let rt_set_field = module.declare_function("rt_set_field", Linkage::Import, &sig)?;

        // Declare: rt_get_field(obj: i64, field_ptr: i64, field_len: i64) -> i64
        let mut sig = module.make_signature();
        for _ in 0..3 {
            sig.params.push(AbiParam::new(types::I64));
        }
        sig.returns.push(AbiParam::new(types::I64));
        let rt_get_field = module.declare_function("rt_get_field", Linkage::Import, &sig)?;

        // Declare: rt_new_array(argc: i64, a0..a7: i64) -> i64
        let mut sig = module.make_signature();
        for _ in 0..9 {
            sig.params.push(AbiParam::new(types::I64));
        }
        sig.returns.push(AbiParam::new(types::I64));
        let rt_new_array = module.declare_function("rt_new_array", Linkage::Import, &sig)?;

        // Declare: rt_get_index(arr: i64, idx: i64) -> i64
        let mut sig = module.make_signature();
        sig.params.push(AbiParam::new(types::I64));
        sig.params.push(AbiParam::new(types::I64));
        sig.returns.push(AbiParam::new(types::I64));
        let rt_get_index = module.declare_function("rt_get_index", Linkage::Import, &sig)?;

        // Declare: rt_make_closure(func_ptr: i64, cap_count: i64, c0..c7: i64) -> i64
        let mut sig = module.make_signature();
        for _ in 0..10 {
            sig.params.push(AbiParam::new(types::I64));
        }
        sig.returns.push(AbiParam::new(types::I64));
        let rt_make_closure = module.declare_function("rt_make_closure", Linkage::Import, &sig)?;

        // Declare: rt_get_capture(index: i64) -> i64
        let mut sig = module.make_signature();
        sig.params.push(AbiParam::new(types::I64));
        sig.returns.push(AbiParam::new(types::I64));
        let rt_get_capture = module.declare_function("rt_get_capture", Linkage::Import, &sig)?;

        // Declare: rt_call_closure(closure: i64, argc: i64, a0..a7: i64) -> i64
        let mut sig = module.make_signature();
        for _ in 0..10 {
            sig.params.push(AbiParam::new(types::I64));
        }
        sig.returns.push(AbiParam::new(types::I64));
        let rt_call_closure = module.declare_function("rt_call_closure", Linkage::Import, &sig)?;

        // Declare: rt_math_pow(base: i64, exp: i64) -> i64
        let mut sig = module.make_signature();
        sig.params.push(AbiParam::new(types::I64));
        sig.params.push(AbiParam::new(types::I64));
        sig.returns.push(AbiParam::new(types::I64));
        let rt_math_pow = module.declare_function("rt_math_pow", Linkage::Import, &sig)?;

        // Declare: rt_math_random() -> i64
        let mut sig = module.make_signature();
        sig.returns.push(AbiParam::new(types::I64));
        let rt_math_random = module.declare_function("rt_math_random", Linkage::Import, &sig)?;

        // Declare: rt_call_method(obj: i64, method_id: i64, argc: i64, a0..a4: i64) -> i64
        let mut sig = module.make_signature();
        for _ in 0..8 {
            sig.params.push(AbiParam::new(types::I64));
        }
        sig.returns.push(AbiParam::new(types::I64));
        let rt_call_method = module.declare_function("rt_call_method", Linkage::Import, &sig)?;

        // Declare: rt_object_keys(obj: i64) -> i64
        let mut sig = module.make_signature();
        sig.params.push(AbiParam::new(types::I64));
        sig.returns.push(AbiParam::new(types::I64));
        let rt_object_keys = module.declare_function("rt_object_keys", Linkage::Import, &sig)?;

        // Declare: rt_object_values(obj: i64) -> i64
        let mut sig = module.make_signature();
        sig.params.push(AbiParam::new(types::I64));
        sig.returns.push(AbiParam::new(types::I64));
        let rt_object_values =
            module.declare_function("rt_object_values", Linkage::Import, &sig)?;

        // Declare: rt_object_entries(obj: i64) -> i64
        let mut sig = module.make_signature();
        sig.params.push(AbiParam::new(types::I64));
        sig.returns.push(AbiParam::new(types::I64));
        let rt_object_entries =
            module.declare_function("rt_object_entries", Linkage::Import, &sig)?;

        // Declare: rt_object_assign(target: i64, source: i64) -> i64
        let mut sig = module.make_signature();
        sig.params.push(AbiParam::new(types::I64));
        sig.params.push(AbiParam::new(types::I64));
        sig.returns.push(AbiParam::new(types::I64));
        let rt_object_assign =
            module.declare_function("rt_object_assign", Linkage::Import, &sig)?;

        // Declare: rt_json_stringify(val: i64) -> i64 and rt_json_parse(val: i64) -> i64
        let mut sig = module.make_signature();
        sig.params.push(AbiParam::new(types::I64));
        sig.returns.push(AbiParam::new(types::I64));
        let rt_json_stringify =
            module.declare_function("rt_json_stringify", Linkage::Import, &sig)?;
        let rt_json_parse = module.declare_function("rt_json_parse", Linkage::Import, &sig)?;
        let rt_array_is_array =
            module.declare_function("rt_array_is_array", Linkage::Import, &sig)?;

        // Declare: rt_date_now() -> i64 (no params)
        let mut sig = module.make_signature();
        sig.returns.push(AbiParam::new(types::I64));
        let rt_date_now = module.declare_function("rt_date_now", Linkage::Import, &sig)?;

        // Declare: Number/String static builtins (i64) -> i64
        let mut sig = module.make_signature();
        sig.params.push(AbiParam::new(types::I64));
        sig.returns.push(AbiParam::new(types::I64));
        let rt_number_parse_int =
            module.declare_function("rt_number_parse_int", Linkage::Import, &sig)?;
        let rt_number_parse_float =
            module.declare_function("rt_number_parse_float", Linkage::Import, &sig)?;
        let rt_number_is_nan =
            module.declare_function("rt_number_is_nan", Linkage::Import, &sig)?;
        let rt_number_is_finite =
            module.declare_function("rt_number_is_finite", Linkage::Import, &sig)?;
        let rt_string_from_char_code =
            module.declare_function("rt_string_from_char_code", Linkage::Import, &sig)?;
        let rt_array_from = module.declare_function("rt_array_from", Linkage::Import, &sig)?;

        // Declare: Promise 1-param functions (i64) -> i64
        // rt_promise_resolve, rt_promise_reject, rt_promise_all, rt_await all take 1 param
        let rt_promise_resolve =
            module.declare_function("rt_promise_resolve", Linkage::Import, &sig)?;
        let rt_promise_reject =
            module.declare_function("rt_promise_reject", Linkage::Import, &sig)?;
        let rt_promise_all = module.declare_function("rt_promise_all", Linkage::Import, &sig)?;
        let rt_promise_new = module.declare_function("rt_promise_new", Linkage::Import, &sig)?;
        let rt_promise_race = module.declare_function("rt_promise_race", Linkage::Import, &sig)?;
        let rt_promise_all_settled =
            module.declare_function("rt_promise_all_settled", Linkage::Import, &sig)?;
        let rt_await = module.declare_function("rt_await", Linkage::Import, &sig)?;

        // Declare: Promise 2-param functions (i64, i64) -> i64
        let mut sig = module.make_signature();
        sig.params.push(AbiParam::new(types::I64));
        sig.params.push(AbiParam::new(types::I64));
        sig.returns.push(AbiParam::new(types::I64));
        let rt_promise_then = module.declare_function("rt_promise_then", Linkage::Import, &sig)?;
        let rt_promise_catch =
            module.declare_function("rt_promise_catch", Linkage::Import, &sig)?;
        let rt_promise_finally =
            module.declare_function("rt_promise_finally", Linkage::Import, &sig)?;

        // Declare: rt_drain_microtasks() -> i64 (no params)
        let mut sig = module.make_signature();
        sig.returns.push(AbiParam::new(types::I64));
        let rt_drain_microtasks =
            module.declare_function("rt_drain_microtasks", Linkage::Import, &sig)?;
        let rt_run_event_loop =
            module.declare_function("rt_run_event_loop", Linkage::Import, &sig)?;

        // Declare: rt_set_timeout(callback: i64, delay: i64) -> i64
        // same sig as rt_promise_then: (i64, i64) -> i64
        let mut sig = module.make_signature();
        sig.params.push(AbiParam::new(types::I64));
        sig.params.push(AbiParam::new(types::I64));
        sig.returns.push(AbiParam::new(types::I64));
        let rt_set_timeout = module.declare_function("rt_set_timeout", Linkage::Import, &sig)?;
        let rt_set_interval = module.declare_function("rt_set_interval", Linkage::Import, &sig)?;

        // Declare: rt_clear_timeout(id: i64) -> i64
        let mut sig = module.make_signature();
        sig.params.push(AbiParam::new(types::I64));
        sig.returns.push(AbiParam::new(types::I64));
        let rt_clear_timeout =
            module.declare_function("rt_clear_timeout", Linkage::Import, &sig)?;
        let rt_clear_interval =
            module.declare_function("rt_clear_interval", Linkage::Import, &sig)?;

        // Declare: rt_regex_new(pattern: i64, flags: i64) -> i64
        let mut sig = module.make_signature();
        sig.params.push(AbiParam::new(types::I64));
        sig.params.push(AbiParam::new(types::I64));
        sig.returns.push(AbiParam::new(types::I64));
        let rt_regex_new = module.declare_function("rt_regex_new", Linkage::Import, &sig)?;
        let rt_regex_test = module.declare_function("rt_regex_test", Linkage::Import, &sig)?;
        let rt_regex_exec = module.declare_function("rt_regex_exec", Linkage::Import, &sig)?;

        // Declare: rt_map_new() -> i64 (no params)
        let mut sig = module.make_signature();
        sig.returns.push(AbiParam::new(types::I64));
        let rt_map_new = module.declare_function("rt_map_new", Linkage::Import, &sig)?;
        let rt_set_new = module.declare_function("rt_set_new", Linkage::Import, &sig)?;

        // Declare: rt_map_set(map: i64, key: i64, value: i64) -> i64
        let mut sig = module.make_signature();
        sig.params.push(AbiParam::new(types::I64));
        sig.params.push(AbiParam::new(types::I64));
        sig.params.push(AbiParam::new(types::I64));
        sig.returns.push(AbiParam::new(types::I64));
        let rt_map_set = module.declare_function("rt_map_set", Linkage::Import, &sig)?;

        // Declare: (obj: i64, key: i64) -> i64 (Map.get/has/delete, Set.add/has/delete)
        let mut sig = module.make_signature();
        sig.params.push(AbiParam::new(types::I64));
        sig.params.push(AbiParam::new(types::I64));
        sig.returns.push(AbiParam::new(types::I64));
        let rt_map_get = module.declare_function("rt_map_get", Linkage::Import, &sig)?;
        let rt_map_has = module.declare_function("rt_map_has", Linkage::Import, &sig)?;
        let rt_map_delete = module.declare_function("rt_map_delete", Linkage::Import, &sig)?;
        let rt_set_add = module.declare_function("rt_set_add", Linkage::Import, &sig)?;
        let rt_set_has = module.declare_function("rt_set_has", Linkage::Import, &sig)?;
        let rt_set_delete = module.declare_function("rt_set_delete", Linkage::Import, &sig)?;

        // Declare: (obj: i64) -> i64 (Map.size/clear, Set.size/clear)
        let mut sig = module.make_signature();
        sig.params.push(AbiParam::new(types::I64));
        sig.returns.push(AbiParam::new(types::I64));
        let rt_map_size = module.declare_function("rt_map_size", Linkage::Import, &sig)?;
        let rt_map_clear = module.declare_function("rt_map_clear", Linkage::Import, &sig)?;
        let rt_set_size = module.declare_function("rt_set_size", Linkage::Import, &sig)?;
        let rt_set_clear = module.declare_function("rt_set_clear", Linkage::Import, &sig)?;
        // Declare: rt_date_new(arg_count: i64, ms_val: i64) -> i64
        let mut sig = module.make_signature();
        sig.params.push(AbiParam::new(types::I64));
        sig.params.push(AbiParam::new(types::I64));
        sig.returns.push(AbiParam::new(types::I64));
        let rt_date_new = module.declare_function("rt_date_new", Linkage::Import, &sig)?;

        // Declare: (date: i64) -> i64 (Date getters + toISOString)
        let mut sig = module.make_signature();
        sig.params.push(AbiParam::new(types::I64));
        sig.returns.push(AbiParam::new(types::I64));
        let rt_date_get_time =
            module.declare_function("rt_date_get_time", Linkage::Import, &sig)?;
        let rt_date_get_full_year =
            module.declare_function("rt_date_get_full_year", Linkage::Import, &sig)?;
        let rt_date_get_month =
            module.declare_function("rt_date_get_month", Linkage::Import, &sig)?;
        let rt_date_get_date =
            module.declare_function("rt_date_get_date", Linkage::Import, &sig)?;
        let rt_date_get_hours =
            module.declare_function("rt_date_get_hours", Linkage::Import, &sig)?;
        let rt_date_get_minutes =
            module.declare_function("rt_date_get_minutes", Linkage::Import, &sig)?;
        let rt_date_get_seconds =
            module.declare_function("rt_date_get_seconds", Linkage::Import, &sig)?;
        let rt_date_to_iso_string =
            module.declare_function("rt_date_to_iso_string", Linkage::Import, &sig)?;

        Ok(Self {
            module,
            rt_console_log,
            rt_str_concat,
            rt_typeof,
            rt_new_object,
            rt_set_field,
            rt_get_field,
            rt_new_array,
            rt_get_index,
            rt_make_closure,
            rt_get_capture,
            rt_call_closure,
            rt_math_pow,
            rt_math_random,
            rt_call_method,
            rt_object_keys,
            rt_object_values,
            rt_object_entries,
            rt_object_assign,
            rt_json_stringify,
            rt_json_parse,
            rt_array_is_array,
            rt_date_now,
            rt_number_parse_int,
            rt_number_parse_float,
            rt_number_is_nan,
            rt_number_is_finite,
            rt_string_from_char_code,
            rt_array_from,
            rt_promise_resolve,
            rt_promise_reject,
            rt_promise_then,
            rt_promise_catch,
            rt_promise_finally,
            rt_promise_all,
            rt_promise_new,
            rt_promise_race,
            rt_promise_all_settled,
            rt_drain_microtasks,
            rt_await,
            rt_set_timeout,
            rt_set_interval,
            rt_clear_timeout,
            rt_clear_interval,
            rt_run_event_loop,
            rt_regex_new,
            rt_regex_test,
            rt_regex_exec,
            rt_map_new,
            rt_map_set,
            rt_map_get,
            rt_map_has,
            rt_map_delete,
            rt_map_size,
            rt_map_clear,
            rt_set_new,
            rt_set_add,
            rt_set_has,
            rt_set_delete,
            rt_set_size,
            rt_set_clear,
            rt_date_new,
            rt_date_get_time,
            rt_date_get_full_year,
            rt_date_get_month,
            rt_date_get_date,
            rt_date_get_hours,
            rt_date_get_minutes,
            rt_date_get_seconds,
            rt_date_to_iso_string,
            string_pool: Vec::new(),
        })
    }

    fn intern_string(&mut self, s: &str) -> u64 {
        let boxed = Box::new(RcString {
            rc: 1,
            data: s.to_string(),
        });
        let ptr = boxed.as_ref() as *const RcString as u64;
        self.string_pool.push(boxed);
        TAG_STRING | (ptr & PTR_MASK)
    }

    pub fn compile(mut self, ir: &IRModule) -> Result<CompiledModule> {
        let entry_idx = ir.entry_function;

        // Declare all functions first
        let mut func_ids = Vec::new();
        for (i, func) in ir.functions.iter().enumerate() {
            let mut sig = self.module.make_signature();
            if i != entry_idx {
                for _ in 0..func.params.len() {
                    sig.params.push(AbiParam::new(types::I64));
                }
                sig.returns.push(AbiParam::new(types::I64));
            }
            let name = if i == entry_idx {
                "_tsac_entry".to_string()
            } else {
                format!("_tsac_fn_{}", i)
            };
            let id = self.module.declare_function(&name, Linkage::Local, &sig)?;
            func_ids.push(id);
        }

        // Compile each function
        for (i, func) in ir.functions.iter().enumerate() {
            if func.blocks.len() == 1 && func.blocks[0].label == "stub" {
                self.compile_stub(func_ids[i], i == entry_idx, func)?;
                continue;
            }
            self.compile_function(func_ids[i], i == entry_idx, func, &func_ids, ir)?;
        }

        self.module.finalize_definitions()?;
        let entry_ptr = self.module.get_finalized_function(func_ids[entry_idx]);

        Ok(CompiledModule {
            _module: self.module,
            entry_ptr,
            _string_pool: self.string_pool,
        })
    }

    fn compile_stub(&mut self, func_id: FuncId, is_entry: bool, func: &IRFunction) -> Result<()> {
        let mut sig = self.module.make_signature();
        if !is_entry {
            for _ in 0..func.params.len() {
                sig.params.push(AbiParam::new(types::I64));
            }
            sig.returns.push(AbiParam::new(types::I64));
        }

        let mut ctx = Context::new();
        ctx.func.signature = sig;

        let mut fb_ctx = FunctionBuilderContext::new();
        let mut builder = FunctionBuilder::new(&mut ctx.func, &mut fb_ctx);

        let entry_block = builder.create_block();
        builder.append_block_params_for_function_params(entry_block);
        builder.switch_to_block(entry_block);
        builder.seal_block(entry_block);

        if is_entry {
            builder.ins().return_(&[]);
        } else {
            let null_val = builder.ins().iconst(types::I64, TAG_NULL as i64);
            builder.ins().return_(&[null_val]);
        }

        builder.finalize();
        self.module.define_function(func_id, &mut ctx)?;
        Ok(())
    }

    fn compile_function(
        &mut self,
        func_id: FuncId,
        is_entry: bool,
        func: &IRFunction,
        all_func_ids: &[FuncId],
        ir: &IRModule,
    ) -> Result<()> {
        let mut sig = self.module.make_signature();
        if !is_entry {
            for _ in 0..func.params.len() {
                sig.params.push(AbiParam::new(types::I64));
            }
            sig.returns.push(AbiParam::new(types::I64));
        }

        let mut ctx = Context::new();
        ctx.func.signature = sig;

        let mut fb_ctx = FunctionBuilderContext::new();
        let mut builder = FunctionBuilder::new(&mut ctx.func, &mut fb_ctx);

        // Create Cranelift blocks for each IR basic block
        let mut cl_blocks = Vec::new();
        for _ in &func.blocks {
            cl_blocks.push(builder.create_block());
        }

        builder.append_block_params_for_function_params(cl_blocks[0]);

        // Allocate Cranelift variables for IR registers
        let max_reg = find_max_reg(func);
        let mut variables: Vec<Variable> = Vec::new();
        let mut f64_variables: Vec<Variable> = Vec::new();
        for _ in 0..=max_reg {
            let var = builder.declare_var(types::I64);
            variables.push(var);
            let f64_var = builder.declare_var(types::F64);
            f64_variables.push(f64_var);
        }
        // Track which registers have a valid f64 shadow
        let mut is_f64 = std::collections::HashSet::<u32>::new();

        // Local variable slots (i64 + f64 shadows)
        let mut local_vars: Vec<Variable> = Vec::new();
        let mut f64_local_vars: Vec<Variable> = Vec::new();
        for _ in 0..func.local_count {
            let var = builder.declare_var(types::I64);
            local_vars.push(var);
            let f64_var = builder.declare_var(types::F64);
            f64_local_vars.push(f64_var);
        }
        let mut is_local_f64 = std::collections::HashSet::<u32>::new();

        // Import runtime helper function references
        let rt_console_log_ref = self
            .module
            .declare_func_in_func(self.rt_console_log, builder.func);
        let rt_str_concat_ref = self
            .module
            .declare_func_in_func(self.rt_str_concat, builder.func);
        let rt_typeof_ref = self
            .module
            .declare_func_in_func(self.rt_typeof, builder.func);
        let rt_new_object_ref = self
            .module
            .declare_func_in_func(self.rt_new_object, builder.func);
        let rt_set_field_ref = self
            .module
            .declare_func_in_func(self.rt_set_field, builder.func);
        let rt_get_field_ref = self
            .module
            .declare_func_in_func(self.rt_get_field, builder.func);
        let rt_new_array_ref = self
            .module
            .declare_func_in_func(self.rt_new_array, builder.func);
        let rt_get_index_ref = self
            .module
            .declare_func_in_func(self.rt_get_index, builder.func);
        let rt_make_closure_ref = self
            .module
            .declare_func_in_func(self.rt_make_closure, builder.func);
        let rt_get_capture_ref = self
            .module
            .declare_func_in_func(self.rt_get_capture, builder.func);
        let rt_call_closure_ref = self
            .module
            .declare_func_in_func(self.rt_call_closure, builder.func);
        let rt_math_pow_ref = self
            .module
            .declare_func_in_func(self.rt_math_pow, builder.func);
        let rt_math_random_ref = self
            .module
            .declare_func_in_func(self.rt_math_random, builder.func);
        let rt_call_method_ref = self
            .module
            .declare_func_in_func(self.rt_call_method, builder.func);
        let rt_object_keys_ref = self
            .module
            .declare_func_in_func(self.rt_object_keys, builder.func);
        let rt_object_values_ref = self
            .module
            .declare_func_in_func(self.rt_object_values, builder.func);
        let rt_object_entries_ref = self
            .module
            .declare_func_in_func(self.rt_object_entries, builder.func);
        let rt_object_assign_ref = self
            .module
            .declare_func_in_func(self.rt_object_assign, builder.func);
        let rt_json_stringify_ref = self
            .module
            .declare_func_in_func(self.rt_json_stringify, builder.func);
        let rt_json_parse_ref = self
            .module
            .declare_func_in_func(self.rt_json_parse, builder.func);
        let rt_array_is_array_ref = self
            .module
            .declare_func_in_func(self.rt_array_is_array, builder.func);
        let rt_date_now_ref = self
            .module
            .declare_func_in_func(self.rt_date_now, builder.func);
        let rt_number_parse_int_ref = self
            .module
            .declare_func_in_func(self.rt_number_parse_int, builder.func);
        let rt_number_parse_float_ref = self
            .module
            .declare_func_in_func(self.rt_number_parse_float, builder.func);
        let rt_number_is_nan_ref = self
            .module
            .declare_func_in_func(self.rt_number_is_nan, builder.func);
        let rt_number_is_finite_ref = self
            .module
            .declare_func_in_func(self.rt_number_is_finite, builder.func);
        let rt_string_from_char_code_ref = self
            .module
            .declare_func_in_func(self.rt_string_from_char_code, builder.func);
        let rt_array_from_ref = self
            .module
            .declare_func_in_func(self.rt_array_from, builder.func);
        let rt_promise_resolve_ref = self
            .module
            .declare_func_in_func(self.rt_promise_resolve, builder.func);
        let rt_promise_reject_ref = self
            .module
            .declare_func_in_func(self.rt_promise_reject, builder.func);
        let rt_promise_then_ref = self
            .module
            .declare_func_in_func(self.rt_promise_then, builder.func);
        let rt_promise_catch_ref = self
            .module
            .declare_func_in_func(self.rt_promise_catch, builder.func);
        let rt_promise_finally_ref = self
            .module
            .declare_func_in_func(self.rt_promise_finally, builder.func);
        let rt_promise_all_ref = self
            .module
            .declare_func_in_func(self.rt_promise_all, builder.func);
        let rt_promise_new_ref = self
            .module
            .declare_func_in_func(self.rt_promise_new, builder.func);
        let rt_promise_race_ref = self
            .module
            .declare_func_in_func(self.rt_promise_race, builder.func);
        let rt_promise_all_settled_ref = self
            .module
            .declare_func_in_func(self.rt_promise_all_settled, builder.func);
        let rt_drain_microtasks_ref = self
            .module
            .declare_func_in_func(self.rt_drain_microtasks, builder.func);
        let rt_await_ref = self
            .module
            .declare_func_in_func(self.rt_await, builder.func);
        let rt_set_timeout_ref = self
            .module
            .declare_func_in_func(self.rt_set_timeout, builder.func);
        let rt_set_interval_ref = self
            .module
            .declare_func_in_func(self.rt_set_interval, builder.func);
        let rt_clear_timeout_ref = self
            .module
            .declare_func_in_func(self.rt_clear_timeout, builder.func);
        let rt_clear_interval_ref = self
            .module
            .declare_func_in_func(self.rt_clear_interval, builder.func);
        let rt_run_event_loop_ref = self
            .module
            .declare_func_in_func(self.rt_run_event_loop, builder.func);
        let rt_regex_new_ref = self
            .module
            .declare_func_in_func(self.rt_regex_new, builder.func);
        let rt_regex_test_ref = self
            .module
            .declare_func_in_func(self.rt_regex_test, builder.func);
        let rt_regex_exec_ref = self
            .module
            .declare_func_in_func(self.rt_regex_exec, builder.func);
        let rt_map_new_ref = self
            .module
            .declare_func_in_func(self.rt_map_new, builder.func);
        let rt_map_set_ref = self
            .module
            .declare_func_in_func(self.rt_map_set, builder.func);
        let rt_map_get_ref = self
            .module
            .declare_func_in_func(self.rt_map_get, builder.func);
        let rt_map_has_ref = self
            .module
            .declare_func_in_func(self.rt_map_has, builder.func);
        let rt_map_delete_ref = self
            .module
            .declare_func_in_func(self.rt_map_delete, builder.func);
        let rt_map_size_ref = self
            .module
            .declare_func_in_func(self.rt_map_size, builder.func);
        let rt_map_clear_ref = self
            .module
            .declare_func_in_func(self.rt_map_clear, builder.func);
        let rt_set_new_ref = self
            .module
            .declare_func_in_func(self.rt_set_new, builder.func);
        let rt_set_add_ref = self
            .module
            .declare_func_in_func(self.rt_set_add, builder.func);
        let rt_set_has_ref = self
            .module
            .declare_func_in_func(self.rt_set_has, builder.func);
        let rt_set_delete_ref = self
            .module
            .declare_func_in_func(self.rt_set_delete, builder.func);
        let rt_set_size_ref = self
            .module
            .declare_func_in_func(self.rt_set_size, builder.func);
        let rt_set_clear_ref = self
            .module
            .declare_func_in_func(self.rt_set_clear, builder.func);
        let rt_date_new_ref = self
            .module
            .declare_func_in_func(self.rt_date_new, builder.func);
        let rt_date_get_time_ref = self
            .module
            .declare_func_in_func(self.rt_date_get_time, builder.func);
        let rt_date_get_full_year_ref = self
            .module
            .declare_func_in_func(self.rt_date_get_full_year, builder.func);
        let rt_date_get_month_ref = self
            .module
            .declare_func_in_func(self.rt_date_get_month, builder.func);
        let rt_date_get_date_ref = self
            .module
            .declare_func_in_func(self.rt_date_get_date, builder.func);
        let rt_date_get_hours_ref = self
            .module
            .declare_func_in_func(self.rt_date_get_hours, builder.func);
        let rt_date_get_minutes_ref = self
            .module
            .declare_func_in_func(self.rt_date_get_minutes, builder.func);
        let rt_date_get_seconds_ref = self
            .module
            .declare_func_in_func(self.rt_date_get_seconds, builder.func);
        let rt_date_to_iso_string_ref = self
            .module
            .declare_func_in_func(self.rt_date_to_iso_string, builder.func);

        // Import user-defined function references
        let mut user_func_refs = Vec::new();
        for &fid in all_func_ids {
            let fref = self.module.declare_func_in_func(fid, builder.func);
            user_func_refs.push(fref);
        }

        // Try/catch handler stack: (catch_block_id, error_dst_reg)
        let mut try_handlers: Vec<(u32, Reg)> = Vec::new();

        // Translate each basic block
        for (block_idx, ir_block) in func.blocks.iter().enumerate() {
            builder.switch_to_block(cl_blocks[block_idx]);

            // Set function params into variables for entry block
            if block_idx == 0 && !is_entry {
                for (p, _) in func.params.iter().enumerate() {
                    let param_val = builder.block_params(cl_blocks[0])[p];
                    if p < variables.len() {
                        builder.def_var(variables[p], param_val);
                    }
                }
            }

            for inst in &ir_block.instructions {
                // Stop emitting after a terminator (dead code after return/jump)
                if is_terminator(inst) {
                    self.translate_inst(
                        inst,
                        &mut builder,
                        &variables,
                        &f64_variables,
                        &mut is_f64,
                        &local_vars,
                        &f64_local_vars,
                        &mut is_local_f64,
                        &cl_blocks,
                        is_entry,
                        rt_console_log_ref,
                        rt_str_concat_ref,
                        rt_typeof_ref,
                        rt_new_object_ref,
                        rt_set_field_ref,
                        rt_get_field_ref,
                        rt_new_array_ref,
                        rt_get_index_ref,
                        rt_make_closure_ref,
                        rt_get_capture_ref,
                        rt_call_closure_ref,
                        rt_math_pow_ref,
                        rt_math_random_ref,
                        rt_call_method_ref,
                        rt_object_keys_ref,
                        rt_object_values_ref,
                        rt_object_entries_ref,
                        rt_object_assign_ref,
                        rt_json_stringify_ref,
                        rt_json_parse_ref,
                        rt_array_is_array_ref,
                        rt_date_now_ref,
                        rt_number_parse_int_ref,
                        rt_number_parse_float_ref,
                        rt_number_is_nan_ref,
                        rt_number_is_finite_ref,
                        rt_string_from_char_code_ref,
                        rt_array_from_ref,
                        rt_promise_resolve_ref,
                        rt_promise_reject_ref,
                        rt_promise_then_ref,
                        rt_promise_catch_ref,
                        rt_promise_finally_ref,
                        rt_promise_all_ref,
                        rt_promise_new_ref,
                        rt_promise_race_ref,
                        rt_promise_all_settled_ref,
                        rt_drain_microtasks_ref,
                        rt_await_ref,
                        rt_set_timeout_ref,
                        rt_set_interval_ref,
                        rt_clear_timeout_ref,
                        rt_clear_interval_ref,
                        rt_run_event_loop_ref,
                        rt_regex_new_ref,
                        rt_regex_test_ref,
                        rt_regex_exec_ref,
                        rt_map_new_ref,
                        rt_map_set_ref,
                        rt_map_get_ref,
                        rt_map_has_ref,
                        rt_map_delete_ref,
                        rt_map_size_ref,
                        rt_map_clear_ref,
                        rt_set_new_ref,
                        rt_set_add_ref,
                        rt_set_has_ref,
                        rt_set_delete_ref,
                        rt_set_size_ref,
                        rt_set_clear_ref,
                        rt_date_new_ref,
                        rt_date_get_time_ref,
                        rt_date_get_full_year_ref,
                        rt_date_get_month_ref,
                        rt_date_get_date_ref,
                        rt_date_get_hours_ref,
                        rt_date_get_minutes_ref,
                        rt_date_get_seconds_ref,
                        rt_date_to_iso_string_ref,
                        &user_func_refs,
                        ir,
                        &mut try_handlers,
                    );
                    break;
                }
                self.translate_inst(
                    inst,
                    &mut builder,
                    &variables,
                    &f64_variables,
                    &mut is_f64,
                    &local_vars,
                    &f64_local_vars,
                    &mut is_local_f64,
                    &cl_blocks,
                    is_entry,
                    rt_console_log_ref,
                    rt_str_concat_ref,
                    rt_typeof_ref,
                    rt_new_object_ref,
                    rt_set_field_ref,
                    rt_get_field_ref,
                    rt_new_array_ref,
                    rt_get_index_ref,
                    rt_make_closure_ref,
                    rt_get_capture_ref,
                    rt_call_closure_ref,
                    rt_math_pow_ref,
                    rt_math_random_ref,
                    rt_call_method_ref,
                    rt_object_keys_ref,
                    rt_object_values_ref,
                    rt_object_entries_ref,
                    rt_object_assign_ref,
                    rt_json_stringify_ref,
                    rt_json_parse_ref,
                    rt_array_is_array_ref,
                    rt_date_now_ref,
                    rt_number_parse_int_ref,
                    rt_number_parse_float_ref,
                    rt_number_is_nan_ref,
                    rt_number_is_finite_ref,
                    rt_string_from_char_code_ref,
                    rt_array_from_ref,
                    rt_promise_resolve_ref,
                    rt_promise_reject_ref,
                    rt_promise_then_ref,
                    rt_promise_catch_ref,
                    rt_promise_finally_ref,
                    rt_promise_all_ref,
                    rt_promise_new_ref,
                    rt_promise_race_ref,
                    rt_promise_all_settled_ref,
                    rt_drain_microtasks_ref,
                    rt_await_ref,
                    rt_set_timeout_ref,
                    rt_set_interval_ref,
                    rt_clear_timeout_ref,
                    rt_clear_interval_ref,
                    rt_run_event_loop_ref,
                    rt_regex_new_ref,
                    rt_regex_test_ref,
                    rt_regex_exec_ref,
                    rt_map_new_ref,
                    rt_map_set_ref,
                    rt_map_get_ref,
                    rt_map_has_ref,
                    rt_map_delete_ref,
                    rt_map_size_ref,
                    rt_map_clear_ref,
                    rt_set_new_ref,
                    rt_set_add_ref,
                    rt_set_has_ref,
                    rt_set_delete_ref,
                    rt_set_size_ref,
                    rt_set_clear_ref,
                    rt_date_new_ref,
                    rt_date_get_time_ref,
                    rt_date_get_full_year_ref,
                    rt_date_get_month_ref,
                    rt_date_get_date_ref,
                    rt_date_get_hours_ref,
                    rt_date_get_minutes_ref,
                    rt_date_get_seconds_ref,
                    rt_date_to_iso_string_ref,
                    &user_func_refs,
                    ir,
                    &mut try_handlers,
                );
            }

            // Add terminator if block doesn't end with one
            if !block_ends_with_terminator(&ir_block.instructions) {
                if is_entry {
                    builder.ins().return_(&[]);
                } else {
                    let null_val = builder.ins().iconst(types::I64, TAG_NULL as i64);
                    builder.ins().return_(&[null_val]);
                }
            }
        }

        // Seal all blocks
        for block in &cl_blocks {
            builder.seal_block(*block);
        }

        builder.finalize();
        self.module.define_function(func_id, &mut ctx)?;
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn translate_inst(
        &mut self,
        inst: &IRInst,
        builder: &mut FunctionBuilder,
        vars: &[Variable],
        f64_vars: &[Variable],
        is_f64: &mut std::collections::HashSet<u32>,
        locals: &[Variable],
        f64_locals: &[Variable],
        is_local_f64: &mut std::collections::HashSet<u32>,
        blocks: &[cranelift_codegen::ir::Block],
        is_entry: bool,
        rt_console_log_ref: cranelift_codegen::ir::FuncRef,
        rt_str_concat_ref: cranelift_codegen::ir::FuncRef,
        rt_typeof_ref: cranelift_codegen::ir::FuncRef,
        rt_new_object_ref: cranelift_codegen::ir::FuncRef,
        rt_set_field_ref: cranelift_codegen::ir::FuncRef,
        rt_get_field_ref: cranelift_codegen::ir::FuncRef,
        rt_new_array_ref: cranelift_codegen::ir::FuncRef,
        rt_get_index_ref: cranelift_codegen::ir::FuncRef,
        rt_make_closure_ref: cranelift_codegen::ir::FuncRef,
        rt_get_capture_ref: cranelift_codegen::ir::FuncRef,
        rt_call_closure_ref: cranelift_codegen::ir::FuncRef,
        rt_math_pow_ref: cranelift_codegen::ir::FuncRef,
        rt_math_random_ref: cranelift_codegen::ir::FuncRef,
        rt_call_method_ref: cranelift_codegen::ir::FuncRef,
        rt_object_keys_ref: cranelift_codegen::ir::FuncRef,
        rt_object_values_ref: cranelift_codegen::ir::FuncRef,
        rt_object_entries_ref: cranelift_codegen::ir::FuncRef,
        rt_object_assign_ref: cranelift_codegen::ir::FuncRef,
        rt_json_stringify_ref: cranelift_codegen::ir::FuncRef,
        rt_json_parse_ref: cranelift_codegen::ir::FuncRef,
        rt_array_is_array_ref: cranelift_codegen::ir::FuncRef,
        rt_date_now_ref: cranelift_codegen::ir::FuncRef,
        rt_number_parse_int_ref: cranelift_codegen::ir::FuncRef,
        rt_number_parse_float_ref: cranelift_codegen::ir::FuncRef,
        rt_number_is_nan_ref: cranelift_codegen::ir::FuncRef,
        rt_number_is_finite_ref: cranelift_codegen::ir::FuncRef,
        rt_string_from_char_code_ref: cranelift_codegen::ir::FuncRef,
        rt_array_from_ref: cranelift_codegen::ir::FuncRef,
        rt_promise_resolve_ref: cranelift_codegen::ir::FuncRef,
        rt_promise_reject_ref: cranelift_codegen::ir::FuncRef,
        rt_promise_then_ref: cranelift_codegen::ir::FuncRef,
        rt_promise_catch_ref: cranelift_codegen::ir::FuncRef,
        rt_promise_finally_ref: cranelift_codegen::ir::FuncRef,
        rt_promise_all_ref: cranelift_codegen::ir::FuncRef,
        rt_promise_new_ref: cranelift_codegen::ir::FuncRef,
        rt_promise_race_ref: cranelift_codegen::ir::FuncRef,
        rt_promise_all_settled_ref: cranelift_codegen::ir::FuncRef,
        rt_drain_microtasks_ref: cranelift_codegen::ir::FuncRef,
        rt_await_ref: cranelift_codegen::ir::FuncRef,
        rt_set_timeout_ref: cranelift_codegen::ir::FuncRef,
        rt_set_interval_ref: cranelift_codegen::ir::FuncRef,
        rt_clear_timeout_ref: cranelift_codegen::ir::FuncRef,
        rt_clear_interval_ref: cranelift_codegen::ir::FuncRef,
        rt_run_event_loop_ref: cranelift_codegen::ir::FuncRef,
        rt_regex_new_ref: cranelift_codegen::ir::FuncRef,
        rt_regex_test_ref: cranelift_codegen::ir::FuncRef,
        rt_regex_exec_ref: cranelift_codegen::ir::FuncRef,
        rt_map_new_ref: cranelift_codegen::ir::FuncRef,
        rt_map_set_ref: cranelift_codegen::ir::FuncRef,
        rt_map_get_ref: cranelift_codegen::ir::FuncRef,
        rt_map_has_ref: cranelift_codegen::ir::FuncRef,
        rt_map_delete_ref: cranelift_codegen::ir::FuncRef,
        rt_map_size_ref: cranelift_codegen::ir::FuncRef,
        rt_map_clear_ref: cranelift_codegen::ir::FuncRef,
        rt_set_new_ref: cranelift_codegen::ir::FuncRef,
        rt_set_add_ref: cranelift_codegen::ir::FuncRef,
        rt_set_has_ref: cranelift_codegen::ir::FuncRef,
        rt_set_delete_ref: cranelift_codegen::ir::FuncRef,
        rt_set_size_ref: cranelift_codegen::ir::FuncRef,
        rt_set_clear_ref: cranelift_codegen::ir::FuncRef,
        rt_date_new_ref: cranelift_codegen::ir::FuncRef,
        rt_date_get_time_ref: cranelift_codegen::ir::FuncRef,
        rt_date_get_full_year_ref: cranelift_codegen::ir::FuncRef,
        rt_date_get_month_ref: cranelift_codegen::ir::FuncRef,
        rt_date_get_date_ref: cranelift_codegen::ir::FuncRef,
        rt_date_get_hours_ref: cranelift_codegen::ir::FuncRef,
        rt_date_get_minutes_ref: cranelift_codegen::ir::FuncRef,
        rt_date_get_seconds_ref: cranelift_codegen::ir::FuncRef,
        rt_date_to_iso_string_ref: cranelift_codegen::ir::FuncRef,
        user_func_refs: &[cranelift_codegen::ir::FuncRef],
        ir: &IRModule,
        try_handlers: &mut Vec<(u32, Reg)>,
    ) {
        let mf = MemFlags::new();

        // Helper closure: get a value as f64, using shadow if available
        macro_rules! get_f64 {
            ($builder:expr, $reg:expr) => {{
                if is_f64.contains(&$reg.0) {
                    $builder.use_var(f64_vars[r($reg)])
                } else {
                    let v = $builder.use_var(vars[r($reg)]);
                    $builder.ins().bitcast(types::F64, mf, v)
                }
            }};
        }

        // Helper: set both i64 and f64 representations for a numeric result
        macro_rules! set_f64 {
            ($builder:expr, $dst:expr, $f64_val:expr) => {{
                let result_i64 = $builder.ins().bitcast(types::I64, mf, $f64_val);
                $builder.def_var(vars[r($dst)], result_i64);
                $builder.def_var(f64_vars[r($dst)], $f64_val);
                is_f64.insert($dst.0);
            }};
        }

        match inst {
            // ─── Constants ───────────────────────────────────────────────
            IRInst::ConstI32 { dst, value } => {
                let fval = *value as f64;
                let bits = fval.to_bits();
                let v = builder.ins().iconst(types::I64, bits as i64);
                builder.def_var(vars[r(dst)], v);
                let f = builder.ins().f64const(fval);
                builder.def_var(f64_vars[r(dst)], f);
                is_f64.insert(dst.0);
            }
            IRInst::ConstF64 { dst, value } => {
                let bits = value.to_bits();
                let v = builder.ins().iconst(types::I64, bits as i64);
                builder.def_var(vars[r(dst)], v);
                let f = builder.ins().f64const(*value);
                builder.def_var(f64_vars[r(dst)], f);
                is_f64.insert(dst.0);
            }
            IRInst::ConstBool { dst, value } => {
                let tag = if *value { TAG_TRUE } else { TAG_FALSE };
                let v = builder.ins().iconst(types::I64, tag as i64);
                builder.def_var(vars[r(dst)], v);
            }
            IRInst::ConstStr { dst, value } => {
                let boxed = self.intern_string(value);
                let v = builder.ins().iconst(types::I64, boxed as i64);
                builder.def_var(vars[r(dst)], v);
            }
            IRInst::ConstNull { dst } => {
                let v = builder.ins().iconst(types::I64, TAG_NULL as i64);
                builder.def_var(vars[r(dst)], v);
            }
            IRInst::Mov { dst, src } => {
                let v = builder.use_var(vars[r(src)]);
                builder.def_var(vars[r(dst)], v);
                if is_f64.contains(&src.0) {
                    let fv = builder.use_var(f64_vars[r(src)]);
                    builder.def_var(f64_vars[r(dst)], fv);
                    is_f64.insert(dst.0);
                }
            }

            // ─── Add: runtime string-or-number dispatch ─────────────────
            IRInst::Add { dst, lhs, rhs, .. } => {
                // Check if either operand is a string (TAG_STRING)
                let l_val = builder.use_var(vars[r(lhs)]);
                let r_val = builder.use_var(vars[r(rhs)]);
                let tag_mask = builder.ins().iconst(types::I64, TAG_TYPE_MASK as i64);
                let str_tag = builder.ins().iconst(types::I64, TAG_STRING as i64);

                let l_tag = builder.ins().band(l_val, tag_mask);
                let l_is_str = builder.ins().icmp(IntCC::Equal, l_tag, str_tag);
                let r_tag = builder.ins().band(r_val, tag_mask);
                let r_is_str = builder.ins().icmp(IntCC::Equal, r_tag, str_tag);
                let either_str = builder.ins().bor(l_is_str, r_is_str);

                let str_block = builder.create_block();
                let num_block = builder.create_block();
                let merge_block = builder.create_block();

                builder
                    .ins()
                    .brif(either_str, str_block, &[], num_block, &[]);

                // String path: call rt_str_concat
                builder.switch_to_block(str_block);
                builder.seal_block(str_block);
                let str_call = builder.ins().call(rt_str_concat_ref, &[l_val, r_val]);
                let str_result = builder.inst_results(str_call)[0];
                builder.def_var(vars[r(dst)], str_result);
                builder.ins().jump(merge_block, &[]);

                // Numeric path: fadd
                builder.switch_to_block(num_block);
                builder.seal_block(num_block);
                let l_f64 = get_f64!(builder, lhs);
                let r_f64 = get_f64!(builder, rhs);
                let sum = builder.ins().fadd(l_f64, r_f64);
                let mf = MemFlags::new();
                let num_result = builder.ins().bitcast(types::I64, mf, sum);
                builder.def_var(vars[r(dst)], num_result);
                builder.ins().jump(merge_block, &[]);

                // Merge — dst variable set on both paths via SSA
                builder.switch_to_block(merge_block);
                builder.seal_block(merge_block);
                is_f64.remove(&dst.0);
            }
            IRInst::Sub { dst, lhs, rhs, .. } => {
                let l_f64 = get_f64!(builder, lhs);
                let r_f64 = get_f64!(builder, rhs);
                let result = builder.ins().fsub(l_f64, r_f64);
                set_f64!(builder, dst, result);
            }
            IRInst::Mul { dst, lhs, rhs, .. } => {
                let l_f64 = get_f64!(builder, lhs);
                let r_f64 = get_f64!(builder, rhs);
                let result = builder.ins().fmul(l_f64, r_f64);
                set_f64!(builder, dst, result);
            }
            IRInst::Div { dst, lhs, rhs, .. } => {
                let l_f64 = get_f64!(builder, lhs);
                let r_f64 = get_f64!(builder, rhs);
                let result = builder.ins().fdiv(l_f64, r_f64);
                set_f64!(builder, dst, result);
            }
            IRInst::Mod { dst, lhs, rhs, .. } => {
                let l_f64 = get_f64!(builder, lhs);
                let r_f64 = get_f64!(builder, rhs);
                let div = builder.ins().fdiv(l_f64, r_f64);
                let floored = builder.ins().floor(div);
                let mul = builder.ins().fmul(floored, r_f64);
                let result = builder.ins().fsub(l_f64, mul);
                set_f64!(builder, dst, result);
            }
            IRInst::Neg { dst, operand, .. } => {
                let v_f64 = get_f64!(builder, operand);
                let result = builder.ins().fneg(v_f64);
                set_f64!(builder, dst, result);
            }

            // ─── Comparisons ─────────────────────────────────────────────
            IRInst::CmpEq { dst, lhs, rhs } => {
                let l = builder.use_var(vars[r(lhs)]);
                let rv = builder.use_var(vars[r(rhs)]);
                let cmp = builder.ins().icmp(IntCC::Equal, l, rv);
                let true_v = builder.ins().iconst(types::I64, TAG_TRUE as i64);
                let false_v = builder.ins().iconst(types::I64, TAG_FALSE as i64);
                let result = builder.ins().select(cmp, true_v, false_v);
                builder.def_var(vars[r(dst)], result);
            }
            IRInst::CmpNeq { dst, lhs, rhs } => {
                let l = builder.use_var(vars[r(lhs)]);
                let rv = builder.use_var(vars[r(rhs)]);
                let cmp = builder.ins().icmp(IntCC::NotEqual, l, rv);
                let true_v = builder.ins().iconst(types::I64, TAG_TRUE as i64);
                let false_v = builder.ins().iconst(types::I64, TAG_FALSE as i64);
                let result = builder.ins().select(cmp, true_v, false_v);
                builder.def_var(vars[r(dst)], result);
            }
            IRInst::CmpLt { dst, lhs, rhs } => {
                let l_f = get_f64!(builder, lhs);
                let r_f = get_f64!(builder, rhs);
                let cmp = builder.ins().fcmp(FloatCC::LessThan, l_f, r_f);
                let true_v = builder.ins().iconst(types::I64, TAG_TRUE as i64);
                let false_v = builder.ins().iconst(types::I64, TAG_FALSE as i64);
                let result = builder.ins().select(cmp, true_v, false_v);
                builder.def_var(vars[r(dst)], result);
            }
            IRInst::CmpLte { dst, lhs, rhs } => {
                let l_f = get_f64!(builder, lhs);
                let r_f = get_f64!(builder, rhs);
                let cmp = builder.ins().fcmp(FloatCC::LessThanOrEqual, l_f, r_f);
                let true_v = builder.ins().iconst(types::I64, TAG_TRUE as i64);
                let false_v = builder.ins().iconst(types::I64, TAG_FALSE as i64);
                let result = builder.ins().select(cmp, true_v, false_v);
                builder.def_var(vars[r(dst)], result);
            }
            IRInst::CmpGt { dst, lhs, rhs } => {
                let l_f = get_f64!(builder, lhs);
                let r_f = get_f64!(builder, rhs);
                let cmp = builder.ins().fcmp(FloatCC::GreaterThan, l_f, r_f);
                let true_v = builder.ins().iconst(types::I64, TAG_TRUE as i64);
                let false_v = builder.ins().iconst(types::I64, TAG_FALSE as i64);
                let result = builder.ins().select(cmp, true_v, false_v);
                builder.def_var(vars[r(dst)], result);
            }
            IRInst::CmpGte { dst, lhs, rhs } => {
                let l_f = get_f64!(builder, lhs);
                let r_f = get_f64!(builder, rhs);
                let cmp = builder.ins().fcmp(FloatCC::GreaterThanOrEqual, l_f, r_f);
                let true_v = builder.ins().iconst(types::I64, TAG_TRUE as i64);
                let false_v = builder.ins().iconst(types::I64, TAG_FALSE as i64);
                let result = builder.ins().select(cmp, true_v, false_v);
                builder.def_var(vars[r(dst)], result);
            }
            IRInst::Not { dst, operand } => {
                let v = builder.use_var(vars[r(operand)]);
                let is_false = builder.ins().icmp_imm(IntCC::Equal, v, TAG_FALSE as i64);
                let is_null = builder.ins().icmp_imm(IntCC::Equal, v, TAG_NULL as i64);
                let is_undef = builder
                    .ins()
                    .icmp_imm(IntCC::Equal, v, TAG_UNDEFINED as i64);
                let is_zero = builder
                    .ins()
                    .icmp_imm(IntCC::Equal, v, 0f64.to_bits() as i64);
                let falsy = builder.ins().bor(is_false, is_null);
                let falsy = builder.ins().bor(falsy, is_undef);
                let falsy = builder.ins().bor(falsy, is_zero);
                let true_v = builder.ins().iconst(types::I64, TAG_TRUE as i64);
                let false_v = builder.ins().iconst(types::I64, TAG_FALSE as i64);
                let result = builder.ins().select(falsy, true_v, false_v);
                builder.def_var(vars[r(dst)], result);
            }

            // ─── String Operations ───────────────────────────────────────
            IRInst::StrConcat { dst, lhs, rhs } => {
                let l = builder.use_var(vars[r(lhs)]);
                let rv = builder.use_var(vars[r(rhs)]);
                let call = builder.ins().call(rt_str_concat_ref, &[l, rv]);
                let result_val = builder.inst_results(call)[0];
                builder.def_var(vars[r(dst)], result_val);
            }

            // ─── Control Flow ────────────────────────────────────────────
            IRInst::BranchIf {
                cond,
                then_block,
                else_block,
            } => {
                let cond_val = builder.use_var(vars[r(cond)]);
                let is_truthy = is_truthy_val(builder, cond_val);
                builder.ins().brif(
                    is_truthy,
                    blocks[*then_block as usize],
                    &[],
                    blocks[*else_block as usize],
                    &[],
                );
            }
            IRInst::Jump { target } => {
                builder.ins().jump(blocks[*target as usize], &[]);
            }
            IRInst::Return { value } => {
                if is_entry {
                    builder.ins().return_(&[]);
                } else {
                    let ret_val = match value {
                        Some(reg) => builder.use_var(vars[r(reg)]),
                        None => builder.ins().iconst(types::I64, TAG_NULL as i64),
                    };
                    builder.ins().return_(&[ret_val]);
                }
            }

            // ─── Local Variables (with f64 tracking) ────────────────────
            IRInst::LoadLocal { dst, slot } => {
                let idx = *slot as usize;
                if idx < locals.len() {
                    let v = builder.use_var(locals[idx]);
                    builder.def_var(vars[r(dst)], v);
                    if is_local_f64.contains(slot) {
                        let fv = builder.use_var(f64_locals[idx]);
                        builder.def_var(f64_vars[r(dst)], fv);
                        is_f64.insert(dst.0);
                    } else {
                        is_f64.remove(&dst.0);
                    }
                } else {
                    let null = builder.ins().iconst(types::I64, TAG_NULL as i64);
                    builder.def_var(vars[r(dst)], null);
                    is_f64.remove(&dst.0);
                }
            }
            IRInst::StoreLocal { slot, src } => {
                let idx = *slot as usize;
                if idx < locals.len() {
                    let v = builder.use_var(vars[r(src)]);
                    builder.def_var(locals[idx], v);
                    if is_f64.contains(&src.0) {
                        let fv = builder.use_var(f64_vars[r(src)]);
                        builder.def_var(f64_locals[idx], fv);
                        is_local_f64.insert(*slot);
                    } else {
                        is_local_f64.remove(slot);
                    }
                }
            }

            // ─── Function Calls ──────────────────────────────────────────
            IRInst::CallDirect {
                dst,
                func_idx,
                args,
            } => {
                let idx = *func_idx as usize;
                if idx < ir.functions.len() {
                    let fn_name = &ir.functions[idx].name;
                    if fn_name == "console.log"
                        || fn_name == "console.error"
                        || fn_name == "console.warn"
                    {
                        let argc = builder.ins().iconst(types::I64, args.len() as i64);
                        let mut call_args = vec![argc];
                        for i in 0..7 {
                            if i < args.len() {
                                call_args.push(builder.use_var(vars[r(&args[i])]));
                            } else {
                                call_args.push(builder.ins().iconst(types::I64, TAG_NULL as i64));
                            }
                        }
                        builder.ins().call(rt_console_log_ref, &call_args);
                        let null = builder.ins().iconst(types::I64, TAG_NULL as i64);
                        builder.def_var(vars[r(dst)], null);

                    // ─── Math.* builtins (native Cranelift intrinsics) ────
                    } else if fn_name == "Math.floor" && args.len() == 1 {
                        let a = get_f64!(builder, &args[0]);
                        let result = builder.ins().floor(a);
                        set_f64!(builder, dst, result);
                    } else if fn_name == "Math.ceil" && args.len() == 1 {
                        let a = get_f64!(builder, &args[0]);
                        let result = builder.ins().ceil(a);
                        set_f64!(builder, dst, result);
                    } else if fn_name == "Math.sqrt" && args.len() == 1 {
                        let a = get_f64!(builder, &args[0]);
                        let result = builder.ins().sqrt(a);
                        set_f64!(builder, dst, result);
                    } else if fn_name == "Math.abs" && args.len() == 1 {
                        let a = get_f64!(builder, &args[0]);
                        let result = builder.ins().fabs(a);
                        set_f64!(builder, dst, result);
                    } else if fn_name == "Math.trunc" && args.len() == 1 {
                        let a = get_f64!(builder, &args[0]);
                        let result = builder.ins().trunc(a);
                        set_f64!(builder, dst, result);
                    } else if fn_name == "Math.round" && args.len() == 1 {
                        let a = get_f64!(builder, &args[0]);
                        let result = builder.ins().nearest(a);
                        set_f64!(builder, dst, result);
                    } else if fn_name == "Math.min" && args.len() == 2 {
                        let a = get_f64!(builder, &args[0]);
                        let b = get_f64!(builder, &args[1]);
                        let result = builder.ins().fmin(a, b);
                        set_f64!(builder, dst, result);
                    } else if fn_name == "Math.max" && args.len() == 2 {
                        let a = get_f64!(builder, &args[0]);
                        let b = get_f64!(builder, &args[1]);
                        let result = builder.ins().fmax(a, b);
                        set_f64!(builder, dst, result);
                    } else if fn_name == "Math.pow" && args.len() == 2 {
                        // pow needs runtime helper — no Cranelift intrinsic
                        let a = get_f64!(builder, &args[0]);
                        let b = get_f64!(builder, &args[1]);
                        let a_i64 = builder.ins().bitcast(types::I64, mf, a);
                        let b_i64 = builder.ins().bitcast(types::I64, mf, b);
                        let call = builder.ins().call(rt_math_pow_ref, &[a_i64, b_i64]);
                        let result_i64 = builder.inst_results(call)[0];
                        builder.def_var(vars[r(dst)], result_i64);
                        let result_f64 = builder.ins().bitcast(types::F64, mf, result_i64);
                        builder.def_var(f64_vars[r(dst)], result_f64);
                        is_f64.insert(dst.0);
                    } else if fn_name == "Math.random" {
                        let call = builder.ins().call(rt_math_random_ref, &[]);
                        let result_i64 = builder.inst_results(call)[0];
                        builder.def_var(vars[r(dst)], result_i64);
                        let result_f64 = builder.ins().bitcast(types::F64, mf, result_i64);
                        builder.def_var(f64_vars[r(dst)], result_f64);
                        is_f64.insert(dst.0);
                    } else if fn_name == "Math.abs" && args.len() == 1 {
                        let a = get_f64!(builder, &args[0]);
                        let result = builder.ins().fabs(a);
                        set_f64!(builder, dst, result);
                    } else if fn_name == "Math.sqrt" && args.len() == 1 {
                        let a = get_f64!(builder, &args[0]);
                        let result = builder.ins().sqrt(a);
                        set_f64!(builder, dst, result);
                    } else if fn_name == "Math.trunc" && args.len() == 1 {
                        let a = get_f64!(builder, &args[0]);
                        let result = builder.ins().trunc(a);
                        set_f64!(builder, dst, result);

                    // ─── Object.* builtins (runtime helpers) ──────────────
                    } else if fn_name == "Object.keys" && args.len() == 1 {
                        let obj = builder.use_var(vars[r(&args[0])]);
                        let call = builder.ins().call(rt_object_keys_ref, &[obj]);
                        let result = builder.inst_results(call)[0];
                        builder.def_var(vars[r(dst)], result);
                    } else if fn_name == "Object.values" && args.len() == 1 {
                        let obj = builder.use_var(vars[r(&args[0])]);
                        let call = builder.ins().call(rt_object_values_ref, &[obj]);
                        let result = builder.inst_results(call)[0];
                        builder.def_var(vars[r(dst)], result);
                    } else if fn_name == "Object.entries" && args.len() == 1 {
                        let obj = builder.use_var(vars[r(&args[0])]);
                        let call = builder.ins().call(rt_object_entries_ref, &[obj]);
                        let result = builder.inst_results(call)[0];
                        builder.def_var(vars[r(dst)], result);
                    } else if fn_name == "Object.assign" && args.len() == 2 {
                        let target = builder.use_var(vars[r(&args[0])]);
                        let source = builder.use_var(vars[r(&args[1])]);
                        let call = builder.ins().call(rt_object_assign_ref, &[target, source]);
                        let result = builder.inst_results(call)[0];
                        builder.def_var(vars[r(dst)], result);

                    // ─── JSON builtins ────────────────────────────────────
                    } else if fn_name == "JSON.stringify" && args.len() == 1 {
                        let val = builder.use_var(vars[r(&args[0])]);
                        let call = builder.ins().call(rt_json_stringify_ref, &[val]);
                        let result = builder.inst_results(call)[0];
                        builder.def_var(vars[r(dst)], result);
                    } else if fn_name == "JSON.parse" && args.len() == 1 {
                        let val = builder.use_var(vars[r(&args[0])]);
                        let call = builder.ins().call(rt_json_parse_ref, &[val]);
                        let result = builder.inst_results(call)[0];
                        builder.def_var(vars[r(dst)], result);

                    // ─── Date builtins ─────────────────────────────────────
                    } else if fn_name == "Date.now" && args.len() == 0 {
                        let call = builder.ins().call(rt_date_now_ref, &[]);
                        let result_i64 = builder.inst_results(call)[0];
                        builder.def_var(vars[r(dst)], result_i64);
                        let result_f64 = builder.ins().bitcast(types::F64, mf, result_i64);
                        builder.def_var(f64_vars[r(dst)], result_f64);
                        is_f64.insert(dst.0);

                    // ─── Array builtins ────────────────────────────────────
                    } else if fn_name == "Array.isArray" && args.len() == 1 {
                        let val = builder.use_var(vars[r(&args[0])]);
                        let call = builder.ins().call(rt_array_is_array_ref, &[val]);
                        let result = builder.inst_results(call)[0];
                        builder.def_var(vars[r(dst)], result);
                    } else if fn_name == "Array.from" && args.len() == 1 {
                        let val = builder.use_var(vars[r(&args[0])]);
                        let call = builder.ins().call(rt_array_from_ref, &[val]);
                        let result = builder.inst_results(call)[0];
                        builder.def_var(vars[r(dst)], result);

                    // ─── Number builtins ────────────────────────────────────
                    } else if fn_name == "Number.parseInt" && args.len() == 1 {
                        let val = builder.use_var(vars[r(&args[0])]);
                        let call = builder.ins().call(rt_number_parse_int_ref, &[val]);
                        let result_i64 = builder.inst_results(call)[0];
                        builder.def_var(vars[r(dst)], result_i64);
                        let result_f64 = builder.ins().bitcast(types::F64, mf, result_i64);
                        builder.def_var(f64_vars[r(dst)], result_f64);
                        is_f64.insert(dst.0);
                    } else if fn_name == "Number.parseFloat" && args.len() == 1 {
                        let val = builder.use_var(vars[r(&args[0])]);
                        let call = builder.ins().call(rt_number_parse_float_ref, &[val]);
                        let result_i64 = builder.inst_results(call)[0];
                        builder.def_var(vars[r(dst)], result_i64);
                        let result_f64 = builder.ins().bitcast(types::F64, mf, result_i64);
                        builder.def_var(f64_vars[r(dst)], result_f64);
                        is_f64.insert(dst.0);
                    } else if fn_name == "Number.isNaN" && args.len() == 1 {
                        let val = builder.use_var(vars[r(&args[0])]);
                        let call = builder.ins().call(rt_number_is_nan_ref, &[val]);
                        let result = builder.inst_results(call)[0];
                        builder.def_var(vars[r(dst)], result);
                    } else if fn_name == "Number.isFinite" && args.len() == 1 {
                        let val = builder.use_var(vars[r(&args[0])]);
                        let call = builder.ins().call(rt_number_is_finite_ref, &[val]);
                        let result = builder.inst_results(call)[0];
                        builder.def_var(vars[r(dst)], result);

                    // ─── String static builtins ────────────────────────────
                    } else if fn_name == "String.fromCharCode" && args.len() == 1 {
                        let val = builder.use_var(vars[r(&args[0])]);
                        let call = builder.ins().call(rt_string_from_char_code_ref, &[val]);
                        let result = builder.inst_results(call)[0];
                        builder.def_var(vars[r(dst)], result);

                    // ─── Promise static builtins ────────────────────────
                    } else if fn_name == "Promise.resolve" && args.len() == 1 {
                        let val = builder.use_var(vars[r(&args[0])]);
                        let call = builder.ins().call(rt_promise_resolve_ref, &[val]);
                        let result = builder.inst_results(call)[0];
                        builder.def_var(vars[r(dst)], result);
                    } else if fn_name == "Promise.reject" && args.len() == 1 {
                        let val = builder.use_var(vars[r(&args[0])]);
                        let call = builder.ins().call(rt_promise_reject_ref, &[val]);
                        let result = builder.inst_results(call)[0];
                        builder.def_var(vars[r(dst)], result);
                    } else if fn_name == "Promise.all" && args.len() == 1 {
                        let val = builder.use_var(vars[r(&args[0])]);
                        let call = builder.ins().call(rt_promise_all_ref, &[val]);
                        let result = builder.inst_results(call)[0];
                        builder.def_var(vars[r(dst)], result);
                    } else if fn_name == "Promise.new" && args.len() == 1 {
                        let executor = builder.use_var(vars[r(&args[0])]);
                        let call = builder.ins().call(rt_promise_new_ref, &[executor]);
                        let result = builder.inst_results(call)[0];
                        builder.def_var(vars[r(dst)], result);
                    } else if fn_name == "Promise.race" && args.len() == 1 {
                        let val = builder.use_var(vars[r(&args[0])]);
                        let call = builder.ins().call(rt_promise_race_ref, &[val]);
                        let result = builder.inst_results(call)[0];
                        builder.def_var(vars[r(dst)], result);
                    } else if fn_name == "Promise.allSettled" && args.len() == 1 {
                        let val = builder.use_var(vars[r(&args[0])]);
                        let call = builder.ins().call(rt_promise_all_settled_ref, &[val]);
                        let result = builder.inst_results(call)[0];
                        builder.def_var(vars[r(dst)], result);

                    // ─── Promise instance methods (.then, .catch, .finally) ──
                    } else if fn_name == "Promise.then" && args.len() == 2 {
                        // args[0] = promise, args[1] = callback
                        let promise = builder.use_var(vars[r(&args[0])]);
                        let cb = builder.use_var(vars[r(&args[1])]);
                        let call = builder.ins().call(rt_promise_then_ref, &[promise, cb]);
                        let result = builder.inst_results(call)[0];
                        builder.def_var(vars[r(dst)], result);
                    } else if fn_name == "Promise.catch" && args.len() == 2 {
                        let promise = builder.use_var(vars[r(&args[0])]);
                        let cb = builder.use_var(vars[r(&args[1])]);
                        let call = builder.ins().call(rt_promise_catch_ref, &[promise, cb]);
                        let result = builder.inst_results(call)[0];
                        builder.def_var(vars[r(dst)], result);
                    } else if fn_name == "Promise.finally" && args.len() == 2 {
                        let promise = builder.use_var(vars[r(&args[0])]);
                        let cb = builder.use_var(vars[r(&args[1])]);
                        let call = builder.ins().call(rt_promise_finally_ref, &[promise, cb]);
                        let result = builder.inst_results(call)[0];
                        builder.def_var(vars[r(dst)], result);

                    // ─── Await ──────────────────────────────────────────
                    } else if fn_name == "__await" && args.len() == 1 {
                        let val = builder.use_var(vars[r(&args[0])]);
                        let call = builder.ins().call(rt_await_ref, &[val]);
                        let result = builder.inst_results(call)[0];
                        builder.def_var(vars[r(dst)], result);

                    // ─── Event loop timers ───────────────────────────────
                    } else if fn_name == "setTimeout" && args.len() == 2 {
                        let cb = builder.use_var(vars[r(&args[0])]);
                        let delay = builder.use_var(vars[r(&args[1])]);
                        let call = builder.ins().call(rt_set_timeout_ref, &[cb, delay]);
                        let result = builder.inst_results(call)[0];
                        builder.def_var(vars[r(dst)], result);
                    } else if fn_name == "setInterval" && args.len() == 2 {
                        let cb = builder.use_var(vars[r(&args[0])]);
                        let delay = builder.use_var(vars[r(&args[1])]);
                        let call = builder.ins().call(rt_set_interval_ref, &[cb, delay]);
                        let result = builder.inst_results(call)[0];
                        builder.def_var(vars[r(dst)], result);
                    } else if fn_name == "clearTimeout" && args.len() == 1 {
                        let id = builder.use_var(vars[r(&args[0])]);
                        let call = builder.ins().call(rt_clear_timeout_ref, &[id]);
                        let result = builder.inst_results(call)[0];
                        builder.def_var(vars[r(dst)], result);
                    } else if fn_name == "clearInterval" && args.len() == 1 {
                        let id = builder.use_var(vars[r(&args[0])]);
                        let call = builder.ins().call(rt_clear_interval_ref, &[id]);
                        let result = builder.inst_results(call)[0];
                        builder.def_var(vars[r(dst)], result);

                    // ─── RegExp ──────────────────────────────────────────
                    } else if fn_name == "RegExp.new" && args.len() == 2 {
                        let pattern = builder.use_var(vars[r(&args[0])]);
                        let flags = builder.use_var(vars[r(&args[1])]);
                        let call = builder.ins().call(rt_regex_new_ref, &[pattern, flags]);
                        let result = builder.inst_results(call)[0];
                        builder.def_var(vars[r(dst)], result);
                    } else if fn_name == "RegExp.new" && args.len() == 1 {
                        let pattern = builder.use_var(vars[r(&args[0])]);
                        let empty = builder.ins().iconst(types::I64, TAG_UNDEFINED as i64);
                        let call = builder.ins().call(rt_regex_new_ref, &[pattern, empty]);
                        let result = builder.inst_results(call)[0];
                        builder.def_var(vars[r(dst)], result);
                    } else if fn_name == "RegExp.test" && args.len() == 2 {
                        let regex = builder.use_var(vars[r(&args[0])]);
                        let str_val = builder.use_var(vars[r(&args[1])]);
                        let call = builder.ins().call(rt_regex_test_ref, &[regex, str_val]);
                        let result = builder.inst_results(call)[0];
                        builder.def_var(vars[r(dst)], result);
                    } else if fn_name == "RegExp.exec" && args.len() == 2 {
                        let regex = builder.use_var(vars[r(&args[0])]);
                        let str_val = builder.use_var(vars[r(&args[1])]);
                        let call = builder.ins().call(rt_regex_exec_ref, &[regex, str_val]);
                        let result = builder.inst_results(call)[0];
                        builder.def_var(vars[r(dst)], result);

                    // ─── Map ──────────────────────────────────────────────
                    } else if fn_name == "Map.new" && args.is_empty() {
                        let call = builder.ins().call(rt_map_new_ref, &[]);
                        let result = builder.inst_results(call)[0];
                        builder.def_var(vars[r(dst)], result);
                    } else if fn_name == "Map.set" && args.len() == 3 {
                        let map = builder.use_var(vars[r(&args[0])]);
                        let key = builder.use_var(vars[r(&args[1])]);
                        let val = builder.use_var(vars[r(&args[2])]);
                        let call = builder.ins().call(rt_map_set_ref, &[map, key, val]);
                        let result = builder.inst_results(call)[0];
                        builder.def_var(vars[r(dst)], result);
                    } else if fn_name == "Map.get" && args.len() == 2 {
                        let map = builder.use_var(vars[r(&args[0])]);
                        let key = builder.use_var(vars[r(&args[1])]);
                        let call = builder.ins().call(rt_map_get_ref, &[map, key]);
                        let result = builder.inst_results(call)[0];
                        builder.def_var(vars[r(dst)], result);
                    } else if fn_name == "Collection.has" && args.len() == 2 {
                        let obj = builder.use_var(vars[r(&args[0])]);
                        let key = builder.use_var(vars[r(&args[1])]);
                        // Try Map first, Set second (runtime handles type checking)
                        let call = builder.ins().call(rt_map_has_ref, &[obj, key]);
                        let result = builder.inst_results(call)[0];
                        builder.def_var(vars[r(dst)], result);
                    } else if fn_name == "Collection.delete" && args.len() == 2 {
                        let obj = builder.use_var(vars[r(&args[0])]);
                        let key = builder.use_var(vars[r(&args[1])]);
                        let call = builder.ins().call(rt_map_delete_ref, &[obj, key]);
                        let result = builder.inst_results(call)[0];
                        builder.def_var(vars[r(dst)], result);
                    } else if fn_name == "Collection.size" && args.len() == 1 {
                        let obj = builder.use_var(vars[r(&args[0])]);
                        let call = builder.ins().call(rt_map_size_ref, &[obj]);
                        let result = builder.inst_results(call)[0];
                        builder.def_var(vars[r(dst)], result);
                    } else if fn_name == "Collection.clear" && args.len() == 1 {
                        let obj = builder.use_var(vars[r(&args[0])]);
                        let call = builder.ins().call(rt_map_clear_ref, &[obj]);
                        let result = builder.inst_results(call)[0];
                        builder.def_var(vars[r(dst)], result);

                    // ─── Set ──────────────────────────────────────────────
                    } else if fn_name == "Set.new" && args.is_empty() {
                        let call = builder.ins().call(rt_set_new_ref, &[]);
                        let result = builder.inst_results(call)[0];
                        builder.def_var(vars[r(dst)], result);
                    } else if fn_name == "Set.add" && args.len() == 2 {
                        let set = builder.use_var(vars[r(&args[0])]);
                        let val = builder.use_var(vars[r(&args[1])]);
                        let call = builder.ins().call(rt_set_add_ref, &[set, val]);
                        let result = builder.inst_results(call)[0];
                        builder.def_var(vars[r(dst)], result);

                    // ─── Date ─────────────────────────────────────────────
                    } else if fn_name == "Date.new" {
                        // rt_date_new(arg_count: u64, ms_val: u64) -> u64
                        let arg_count = builder.ins().iconst(types::I64, args.len() as i64);
                        let ms_val = if args.is_empty() {
                            builder.ins().iconst(types::I64, 0)
                        } else {
                            builder.use_var(vars[r(&args[0])])
                        };
                        let call = builder.ins().call(rt_date_new_ref, &[arg_count, ms_val]);
                        let result = builder.inst_results(call)[0];
                        builder.def_var(vars[r(dst)], result);
                    } else if fn_name == "Date.getTime" && args.len() == 1 {
                        let date = builder.use_var(vars[r(&args[0])]);
                        let call = builder.ins().call(rt_date_get_time_ref, &[date]);
                        let result = builder.inst_results(call)[0];
                        builder.def_var(vars[r(dst)], result);
                    } else if fn_name == "Date.getFullYear" && args.len() == 1 {
                        let date = builder.use_var(vars[r(&args[0])]);
                        let call = builder.ins().call(rt_date_get_full_year_ref, &[date]);
                        let result = builder.inst_results(call)[0];
                        builder.def_var(vars[r(dst)], result);
                    } else if fn_name == "Date.getMonth" && args.len() == 1 {
                        let date = builder.use_var(vars[r(&args[0])]);
                        let call = builder.ins().call(rt_date_get_month_ref, &[date]);
                        let result = builder.inst_results(call)[0];
                        builder.def_var(vars[r(dst)], result);
                    } else if fn_name == "Date.getDate" && args.len() == 1 {
                        let date = builder.use_var(vars[r(&args[0])]);
                        let call = builder.ins().call(rt_date_get_date_ref, &[date]);
                        let result = builder.inst_results(call)[0];
                        builder.def_var(vars[r(dst)], result);
                    } else if fn_name == "Date.getHours" && args.len() == 1 {
                        let date = builder.use_var(vars[r(&args[0])]);
                        let call = builder.ins().call(rt_date_get_hours_ref, &[date]);
                        let result = builder.inst_results(call)[0];
                        builder.def_var(vars[r(dst)], result);
                    } else if fn_name == "Date.getMinutes" && args.len() == 1 {
                        let date = builder.use_var(vars[r(&args[0])]);
                        let call = builder.ins().call(rt_date_get_minutes_ref, &[date]);
                        let result = builder.inst_results(call)[0];
                        builder.def_var(vars[r(dst)], result);
                    } else if fn_name == "Date.getSeconds" && args.len() == 1 {
                        let date = builder.use_var(vars[r(&args[0])]);
                        let call = builder.ins().call(rt_date_get_seconds_ref, &[date]);
                        let result = builder.inst_results(call)[0];
                        builder.def_var(vars[r(dst)], result);
                    } else if fn_name == "Date.toISOString" && args.len() == 1 {
                        let date = builder.use_var(vars[r(&args[0])]);
                        let call = builder.ins().call(rt_date_to_iso_string_ref, &[date]);
                        let result = builder.inst_results(call)[0];
                        builder.def_var(vars[r(dst)], result);

                    // ─── Drain microtasks ────────────────────────────────
                    } else if fn_name == "__drain_microtasks" && args.len() == 0 {
                        let call = builder.ins().call(rt_drain_microtasks_ref, &[]);
                        let result = builder.inst_results(call)[0];
                        builder.def_var(vars[r(dst)], result);
                    } else if idx < user_func_refs.len() {
                        let call_args: Vec<CLValue> = args
                            .iter()
                            .map(|reg| builder.use_var(vars[r(reg)]))
                            .collect();
                        let call = builder.ins().call(user_func_refs[idx], &call_args);
                        let results = builder.inst_results(call);
                        if !results.is_empty() {
                            builder.def_var(vars[r(dst)], results[0]);
                        } else {
                            let null = builder.ins().iconst(types::I64, TAG_NULL as i64);
                            builder.def_var(vars[r(dst)], null);
                        }
                    } else {
                        let null = builder.ins().iconst(types::I64, TAG_NULL as i64);
                        builder.def_var(vars[r(dst)], null);
                    }
                } else {
                    let null = builder.ins().iconst(types::I64, TAG_NULL as i64);
                    builder.def_var(vars[r(dst)], null);
                }
            }

            // ─── Phi Nodes ───────────────────────────────────────────────
            IRInst::Phi { dst, incoming } => {
                if let Some((src, _)) = incoming.first() {
                    let v = builder.use_var(vars[r(src)]);
                    builder.def_var(vars[r(dst)], v);
                } else {
                    let null = builder.ins().iconst(types::I64, TAG_NULL as i64);
                    builder.def_var(vars[r(dst)], null);
                }
            }

            // ─── TypeOf ──────────────────────────────────────────────────
            IRInst::TypeOf { dst, operand } => {
                let v = builder.use_var(vars[r(operand)]);
                let call = builder.ins().call(rt_typeof_ref, &[v]);
                let result = builder.inst_results(call)[0];
                builder.def_var(vars[r(dst)], result);
            }

            // ─── Objects ─────────────────────────────────────────────────
            IRInst::NewObject { dst } => {
                let call = builder.ins().call(rt_new_object_ref, &[]);
                let result = builder.inst_results(call)[0];
                builder.def_var(vars[r(dst)], result);
            }
            IRInst::SetField {
                object,
                field,
                value,
            } => {
                let obj_val = builder.use_var(vars[r(object)]);
                let val = builder.use_var(vars[r(value)]);
                // Leak the field name bytes so pointer survives permanently
                let leaked: &'static [u8] = Box::leak(field.as_bytes().to_vec().into_boxed_slice());
                let field_ptr = builder.ins().iconst(types::I64, leaked.as_ptr() as i64);
                let field_len = builder.ins().iconst(types::I64, leaked.len() as i64);
                builder
                    .ins()
                    .call(rt_set_field_ref, &[obj_val, field_ptr, field_len, val]);
            }
            IRInst::GetField { dst, object, field } => {
                let obj_val = builder.use_var(vars[r(object)]);
                let leaked: &'static [u8] = Box::leak(field.as_bytes().to_vec().into_boxed_slice());
                let field_ptr = builder.ins().iconst(types::I64, leaked.as_ptr() as i64);
                let field_len = builder.ins().iconst(types::I64, leaked.len() as i64);
                let call = builder
                    .ins()
                    .call(rt_get_field_ref, &[obj_val, field_ptr, field_len]);
                let result = builder.inst_results(call)[0];
                builder.def_var(vars[r(dst)], result);
            }

            // ─── Arrays ──────────────────────────────────────────────────
            IRInst::NewArray { dst, elements } => {
                let argc = builder.ins().iconst(types::I64, elements.len() as i64);
                let mut call_args = vec![argc];
                for elem in elements.iter().take(8) {
                    call_args.push(builder.use_var(vars[r(elem)]));
                }
                // Pad to 9 args (argc + 8 element slots)
                while call_args.len() < 9 {
                    let zero = builder.ins().iconst(types::I64, 0);
                    call_args.push(zero);
                }
                let call = builder.ins().call(rt_new_array_ref, &call_args);
                let result = builder.inst_results(call)[0];
                builder.def_var(vars[r(dst)], result);
            }
            IRInst::GetIndex { dst, object, index } => {
                let arr_val = builder.use_var(vars[r(object)]);
                let idx_val = builder.use_var(vars[r(index)]);
                let call = builder.ins().call(rt_get_index_ref, &[arr_val, idx_val]);
                let result = builder.inst_results(call)[0];
                builder.def_var(vars[r(dst)], result);
            }

            // ─── Closures ─────────────────────────────────────────────
            IRInst::MakeClosure {
                dst,
                func_idx,
                captures,
            } => {
                // Get the function address for this closure's compiled function
                let idx = *func_idx as usize;
                if idx < user_func_refs.len() {
                    let func_addr = builder.ins().func_addr(types::I64, user_func_refs[idx]);
                    let cap_count = builder.ins().iconst(types::I64, captures.len() as i64);

                    // Build args: func_ptr, cap_count, c0..c7
                    let mut call_args = vec![func_addr, cap_count];
                    for i in 0..8 {
                        if i < captures.len() {
                            call_args.push(builder.use_var(vars[r(&captures[i])]));
                        } else {
                            call_args.push(builder.ins().iconst(types::I64, 0));
                        }
                    }
                    let call = builder.ins().call(rt_make_closure_ref, &call_args);
                    let result = builder.inst_results(call)[0];
                    builder.def_var(vars[r(dst)], result);
                } else {
                    let null = builder.ins().iconst(types::I64, TAG_NULL as i64);
                    builder.def_var(vars[r(dst)], null);
                }
            }
            IRInst::GetCapture { dst, index } => {
                let idx_val = builder.ins().iconst(types::I64, *index as i64);
                let call = builder.ins().call(rt_get_capture_ref, &[idx_val]);
                let result = builder.inst_results(call)[0];
                builder.def_var(vars[r(dst)], result);
            }
            IRInst::Call { dst, callee, args } => {
                // Dynamic call — the callee is a closure value
                let callee_val = builder.use_var(vars[r(callee)]);
                let argc = builder.ins().iconst(types::I64, args.len() as i64);

                let mut call_args = vec![callee_val, argc];
                for i in 0..8 {
                    if i < args.len() {
                        call_args.push(builder.use_var(vars[r(&args[i])]));
                    } else {
                        call_args.push(builder.ins().iconst(types::I64, 0));
                    }
                }
                let call = builder.ins().call(rt_call_closure_ref, &call_args);
                let result = builder.inst_results(call)[0];
                builder.def_var(vars[r(dst)], result);
            }

            // ─── Class instances ─────────────────────────────────────────
            IRInst::NewInstance { dst, .. } => {
                // Allocate a fresh heap object — same as NewObject
                let call = builder.ins().call(rt_new_object_ref, &[]);
                let result = builder.inst_results(call)[0];
                builder.def_var(vars[r(dst)], result);
            }

            // ─── Method calls → rt_call_method dispatcher ────────────────
            IRInst::CallMethod {
                dst,
                object,
                method,
                args,
            } => {
                let mid = method_name_to_id(method);
                let obj_val = builder.use_var(vars[r(object)]);
                let method_id = builder.ins().iconst(types::I64, mid as i64);
                let argc = builder.ins().iconst(types::I64, args.len() as i64);

                let mut call_args = vec![obj_val, method_id, argc];
                for i in 0..5 {
                    if i < args.len() {
                        call_args.push(builder.use_var(vars[r(&args[i])]));
                    } else {
                        call_args.push(builder.ins().iconst(types::I64, 0));
                    }
                }
                let call = builder.ins().call(rt_call_method_ref, &call_args);
                let result = builder.inst_results(call)[0];
                builder.def_var(vars[r(dst)], result);
            }

            // ─── Try/Catch and Throw ─────────────────────────────────────
            IRInst::SetTryHandler {
                catch_block,
                error_dst,
            } => {
                try_handlers.push((*catch_block, *error_dst));
            }
            IRInst::ClearTryHandler => {
                try_handlers.pop();
            }
            IRInst::Throw { src } => {
                if let Some(&(catch_block_id, error_dst)) = try_handlers.last() {
                    let val = builder.use_var(vars[r(src)]);
                    builder.def_var(vars[error_dst.0 as usize], val);
                    builder.ins().jump(blocks[catch_block_id as usize], &[]);
                } else {
                    // Unhandled throw — return undefined
                    if is_entry {
                        builder.ins().return_(&[]);
                    } else {
                        let undef = builder.ins().iconst(types::I64, TAG_UNDEFINED as i64);
                        builder.ins().return_(&[undef]);
                    }
                }
            }

            IRInst::Nop => {}
        }
    }
}

fn is_truthy_val(builder: &mut FunctionBuilder, val: CLValue) -> CLValue {
    let not_false = builder
        .ins()
        .icmp_imm(IntCC::NotEqual, val, TAG_FALSE as i64);
    let not_null = builder
        .ins()
        .icmp_imm(IntCC::NotEqual, val, TAG_NULL as i64);
    let not_undef = builder
        .ins()
        .icmp_imm(IntCC::NotEqual, val, TAG_UNDEFINED as i64);
    let not_zero = builder
        .ins()
        .icmp_imm(IntCC::NotEqual, val, 0f64.to_bits() as i64);
    let t1 = builder.ins().band(not_false, not_null);
    let t2 = builder.ins().band(t1, not_undef);
    builder.ins().band(t2, not_zero)
}

fn find_max_reg(func: &IRFunction) -> u32 {
    let mut max = 0u32;
    for block in &func.blocks {
        for inst in &block.instructions {
            for reg in inst_regs(inst) {
                if reg > max {
                    max = reg;
                }
            }
        }
    }
    max + 1
}

fn inst_regs(inst: &IRInst) -> Vec<u32> {
    let mut regs = Vec::new();
    match inst {
        IRInst::ConstI32 { dst, .. }
        | IRInst::ConstF64 { dst, .. }
        | IRInst::ConstBool { dst, .. }
        | IRInst::ConstStr { dst, .. }
        | IRInst::ConstNull { dst }
        | IRInst::NewObject { dst }
        | IRInst::GetCapture { dst, .. }
        | IRInst::NewInstance { dst, .. } => {
            regs.push(dst.0);
        }
        IRInst::Mov { dst, src } => {
            regs.push(dst.0);
            regs.push(src.0);
        }
        IRInst::Add { dst, lhs, rhs, .. }
        | IRInst::Sub { dst, lhs, rhs, .. }
        | IRInst::Mul { dst, lhs, rhs, .. }
        | IRInst::Div { dst, lhs, rhs, .. }
        | IRInst::Mod { dst, lhs, rhs, .. }
        | IRInst::CmpEq { dst, lhs, rhs }
        | IRInst::CmpNeq { dst, lhs, rhs }
        | IRInst::CmpLt { dst, lhs, rhs }
        | IRInst::CmpLte { dst, lhs, rhs }
        | IRInst::CmpGt { dst, lhs, rhs }
        | IRInst::CmpGte { dst, lhs, rhs }
        | IRInst::StrConcat { dst, lhs, rhs } => {
            regs.push(dst.0);
            regs.push(lhs.0);
            regs.push(rhs.0);
        }
        IRInst::Not { dst, operand }
        | IRInst::Neg { dst, operand, .. }
        | IRInst::TypeOf { dst, operand } => {
            regs.push(dst.0);
            regs.push(operand.0);
        }
        IRInst::Call { dst, callee, args } => {
            regs.push(dst.0);
            regs.push(callee.0);
            regs.extend(args.iter().map(|a| a.0));
        }
        IRInst::CallDirect { dst, args, .. } => {
            regs.push(dst.0);
            regs.extend(args.iter().map(|a| a.0));
        }
        IRInst::CallMethod {
            dst, object, args, ..
        } => {
            regs.push(dst.0);
            regs.push(object.0);
            regs.extend(args.iter().map(|a| a.0));
        }
        IRInst::LoadLocal { dst, .. } => regs.push(dst.0),
        IRInst::StoreLocal { src, .. } => regs.push(src.0),
        IRInst::GetField { dst, object, .. } | IRInst::GetIndex { dst, object, .. } => {
            regs.push(dst.0);
            regs.push(object.0);
        }
        IRInst::SetField { object, value, .. } => {
            regs.push(object.0);
            regs.push(value.0);
        }
        IRInst::NewArray { dst, elements } => {
            regs.push(dst.0);
            regs.extend(elements.iter().map(|e| e.0));
        }
        IRInst::BranchIf { cond, .. } => regs.push(cond.0),
        IRInst::Return { value } => {
            if let Some(r) = value {
                regs.push(r.0);
            }
        }
        IRInst::Phi { dst, incoming } => {
            regs.push(dst.0);
            for (r, _) in incoming {
                regs.push(r.0);
            }
        }
        IRInst::MakeClosure { dst, captures, .. } => {
            regs.push(dst.0);
            regs.extend(captures.iter().map(|c| c.0));
        }
        IRInst::SetTryHandler { error_dst, .. } => regs.push(error_dst.0),
        IRInst::Throw { src } => regs.push(src.0),
        _ => {}
    }
    regs
}

fn is_terminator(inst: &IRInst) -> bool {
    matches!(
        inst,
        IRInst::Jump { .. }
            | IRInst::BranchIf { .. }
            | IRInst::Return { .. }
            | IRInst::Throw { .. }
    )
}

fn block_ends_with_terminator(insts: &[IRInst]) -> bool {
    insts.last().map_or(false, is_terminator)
}

/// High-level API: compile and run an IR module natively
pub fn compile_and_run(ir: &IRModule) -> Result<()> {
    let compiler = NativeCompiler::new()?;
    let compiled = compiler.compile(ir)?;
    compiled.execute();
    Ok(())
}
