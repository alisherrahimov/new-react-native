//! tsac-jsi: JSI (JavaScript Interface) bridge for React Native
//!
//! Exposes `extern "C"` functions that the C++ `TsacRuntime` shim calls
//! to implement `facebook::jsi::Runtime`.
//!
//! This crate is self-contained — it duplicates NaN-boxing constants from
//! tsac-codegen-native rather than depending on internal types directly.

use std::cell::RefCell;
use std::collections::HashMap;

use std::os::raw::c_char;
use std::sync::atomic::{AtomicU64, Ordering};

// ─── NaN-boxing tags (must match tsac-codegen-native) ───────────────────────

const TAG_TYPE_MASK: u64 = 0xFFFF_0000_0000_0000;
const PTR_MASK: u64 = 0x0000_FFFF_FFFF_FFFF;
const TAG_NULL: u64 = 0x7FF8_0000_0000_0000;
const TAG_UNDEFINED: u64 = 0x7FF9_0000_0000_0000;
#[allow(dead_code)]
const TAG_BOOL_BASE: u64 = 0x7FFA_0000_0000_0000;
const TAG_TRUE: u64 = 0x7FFA_0000_0000_0001;
const TAG_FALSE: u64 = 0x7FFA_0000_0000_0000;
const TAG_OBJECT: u64 = 0x7FFB_0000_0000_0000;
const TAG_STRING: u64 = 0x7FFC_0000_0000_0000;
const TAG_ARRAY: u64 = 0x7FFD_0000_0000_0000;
const TAG_CLOSURE: u64 = 0x7FFE_0000_0000_0000;
#[allow(dead_code)]
const TAG_PROMISE: u64 = 0x7FFF_0000_0000_0000;

/// Value type codes returned by tsac_get_value_type
const TSAC_TYPE_NUMBER: u8 = 0;
const TSAC_TYPE_UNDEFINED: u8 = 1;
const TSAC_TYPE_NULL: u8 = 2;
const TSAC_TYPE_BOOL: u8 = 3;
const TSAC_TYPE_STRING: u8 = 4;
const TSAC_TYPE_OBJECT: u8 = 5;
const TSAC_TYPE_ARRAY: u8 = 6;
const TSAC_TYPE_FUNCTION: u8 = 7;

// ─── Mirrored ARC types (layout must match tsac-codegen-native) ─────────────

#[repr(C)]
struct RcObject {
    rc: u32,
    data: RefCell<HashMap<String, u64>>,
}

#[repr(C)]
struct RcArray {
    rc: u32,
    data: RefCell<Vec<u64>>,
}

#[repr(C)]
struct RcString {
    rc: u32,
    data: String,
}

impl std::ops::Deref for RcString {
    type Target = String;
    fn deref(&self) -> &Self::Target {
        &self.data
    }
}

// ─── Handle table ───────────────────────────────────────────────────────────
//
// JSI uses opaque `PointerValue*` handles for managed objects.
// We map handle IDs (u64) → NaN-boxed tsac values.

static NEXT_HANDLE: AtomicU64 = AtomicU64::new(1);

/// The Rust-side state for a TsacRuntime instance.
pub struct TsacState {
    handles: HashMap<u64, u64>,
    global_object: u64,
    /// Set of handle IDs that are host functions (callable from C++)
    host_function_handles: std::collections::HashSet<u64>,
    /// Set of handle IDs that are host objects (backed by C++ HostObject)
    host_object_handles: std::collections::HashSet<u64>,
}

impl TsacState {
    fn new() -> Self {
        let global = alloc_object(HashMap::new());
        TsacState {
            handles: HashMap::new(),
            global_object: global,
            host_function_handles: std::collections::HashSet::new(),
            host_object_handles: std::collections::HashSet::new(),
        }
    }

    fn alloc_handle(&mut self, value: u64) -> u64 {
        let id = NEXT_HANDLE.fetch_add(1, Ordering::Relaxed);
        self.handles.insert(id, value);
        id
    }

    fn get_handle(&self, handle_id: u64) -> u64 {
        self.handles
            .get(&handle_id)
            .copied()
            .unwrap_or(TAG_UNDEFINED)
    }

    fn remove_handle(&mut self, handle_id: u64) {
        self.handles.remove(&handle_id);
    }
}

// ─── Local allocation helpers ───────────────────────────────────────────────

fn alloc_object(map: HashMap<String, u64>) -> u64 {
    let obj = Box::new(RcObject {
        rc: 1,
        data: RefCell::new(map),
    });
    let ptr = Box::into_raw(obj) as u64;
    TAG_OBJECT | (ptr & PTR_MASK)
}

fn alloc_array(vec: Vec<u64>) -> u64 {
    let arr = Box::new(RcArray {
        rc: 1,
        data: RefCell::new(vec),
    });
    let ptr = Box::into_raw(arr) as u64;
    TAG_ARRAY | (ptr & PTR_MASK)
}

fn alloc_string(s: String) -> u64 {
    let boxed = Box::new(RcString { rc: 1, data: s });
    let ptr = Box::into_raw(boxed) as u64;
    TAG_STRING | (ptr & PTR_MASK)
}

// ─── FFI: Lifecycle ─────────────────────────────────────────────────────────

#[no_mangle]
pub extern "C" fn tsac_runtime_new() -> *mut TsacState {
    Box::into_raw(Box::new(TsacState::new()))
}

#[no_mangle]
pub unsafe extern "C" fn tsac_runtime_destroy(state: *mut TsacState) {
    if !state.is_null() {
        drop(Box::from_raw(state));
    }
}

// ─── FFI: Evaluation ────────────────────────────────────────────────────────

#[no_mangle]
pub unsafe extern "C" fn tsac_runtime_eval(
    state: *mut TsacState,
    code: *const u8,
    code_len: usize,
    _source_url: *const c_char,
) -> u64 {
    let state = &mut *state;
    let source = std::str::from_utf8(std::slice::from_raw_parts(code, code_len)).unwrap_or("");

    match compile_and_run(source) {
        Ok(result) => state.alloc_handle(result),
        Err(_) => state.alloc_handle(TAG_UNDEFINED),
    }
}

fn compile_and_run(source: &str) -> Result<u64, String> {
    let path = std::path::Path::new("<eval>");
    let ast = tsac_parser::parser::parse_source(source, path).map_err(|e| format!("{:?}", e))?;
    let mut builder = tsac_ir::IRBuilder::new();
    let ir = builder.lower_module(&ast);
    tsac_codegen_native::compile_and_run(&ir).map_err(|e| format!("{:?}", e))?;
    Ok(TAG_UNDEFINED)
}

// ─── FFI: Global ────────────────────────────────────────────────────────────

#[no_mangle]
pub unsafe extern "C" fn tsac_runtime_global(state: *mut TsacState) -> u64 {
    let state = &mut *state;
    state.alloc_handle(state.global_object)
}

#[no_mangle]
pub extern "C" fn tsac_runtime_description() -> *const c_char {
    b"TsacRuntime\0".as_ptr() as *const c_char
}

// ─── FFI: Strings ───────────────────────────────────────────────────────────

#[no_mangle]
pub unsafe extern "C" fn tsac_create_string(
    state: *mut TsacState,
    data: *const u8,
    len: usize,
) -> u64 {
    let state = &mut *state;
    let s = std::str::from_utf8(std::slice::from_raw_parts(data, len))
        .unwrap_or("")
        .to_string();
    let val = alloc_string(s);
    state.alloc_handle(val)
}

#[no_mangle]
pub unsafe extern "C" fn tsac_string_utf8(
    state: *mut TsacState,
    handle: u64,
    out_len: *mut usize,
) -> *const u8 {
    let state = &*state;
    let val = state.get_handle(handle);
    if (val & TAG_TYPE_MASK) != TAG_STRING {
        *out_len = 0;
        return std::ptr::null();
    }
    let ptr = (val & PTR_MASK) as *const RcString;
    if ptr.is_null() {
        *out_len = 0;
        return std::ptr::null();
    }
    let s: &str = &(*ptr);
    *out_len = s.len();
    s.as_ptr()
}

// ─── FFI: PropNameID ────────────────────────────────────────────────────────

#[no_mangle]
pub unsafe extern "C" fn tsac_create_propnameid(
    state: *mut TsacState,
    data: *const u8,
    len: usize,
) -> u64 {
    tsac_create_string(state, data, len)
}

#[no_mangle]
pub unsafe extern "C" fn tsac_propnameid_utf8(
    state: *mut TsacState,
    handle: u64,
    out_len: *mut usize,
) -> *const u8 {
    tsac_string_utf8(state, handle, out_len)
}

#[no_mangle]
pub unsafe extern "C" fn tsac_propnameid_compare(state: *mut TsacState, a: u64, b: u64) -> bool {
    let state = &*state;
    let va = state.get_handle(a);
    let vb = state.get_handle(b);
    if (va & TAG_TYPE_MASK) == TAG_STRING && (vb & TAG_TYPE_MASK) == TAG_STRING {
        let pa = (va & PTR_MASK) as *const RcString;
        let pb = (vb & PTR_MASK) as *const RcString;
        if !pa.is_null() && !pb.is_null() {
            return (*pa).data == (*pb).data;
        }
    }
    false
}

// ─── FFI: Objects ───────────────────────────────────────────────────────────

#[no_mangle]
pub unsafe extern "C" fn tsac_create_object(state: *mut TsacState) -> u64 {
    let state = &mut *state;
    let val = alloc_object(HashMap::new());
    state.alloc_handle(val)
}

#[no_mangle]
pub unsafe extern "C" fn tsac_get_property(
    state: *mut TsacState,
    obj_handle: u64,
    name_handle: u64,
) -> u64 {
    let state = &mut *state;
    let obj_val = state.get_handle(obj_handle);
    let name_val = state.get_handle(name_handle);

    if (obj_val & TAG_TYPE_MASK) != TAG_OBJECT {
        return state.alloc_handle(TAG_UNDEFINED);
    }
    let name_ptr = (name_val & PTR_MASK) as *const RcString;
    if name_ptr.is_null() {
        return state.alloc_handle(TAG_UNDEFINED);
    }
    let name: &str = &(*name_ptr);

    let obj_ptr = (obj_val & PTR_MASK) as *const RcObject;
    if obj_ptr.is_null() {
        return state.alloc_handle(TAG_UNDEFINED);
    }

    let result = (*obj_ptr)
        .data
        .borrow()
        .get(name)
        .copied()
        .unwrap_or(TAG_UNDEFINED);
    state.alloc_handle(result)
}

#[no_mangle]
pub unsafe extern "C" fn tsac_set_property(
    state: *mut TsacState,
    obj_handle: u64,
    name_handle: u64,
    value_handle: u64,
) {
    let state = &mut *state;
    let obj_val = state.get_handle(obj_handle);
    let name_val = state.get_handle(name_handle);
    let val = state.get_handle(value_handle);

    if (obj_val & TAG_TYPE_MASK) != TAG_OBJECT {
        return;
    }
    let name_ptr = (name_val & PTR_MASK) as *const RcString;
    if name_ptr.is_null() {
        return;
    }
    let name: &str = &(*name_ptr);

    let obj_ptr = (obj_val & PTR_MASK) as *const RcObject;
    if obj_ptr.is_null() {
        return;
    }
    (*obj_ptr).data.borrow_mut().insert(name.to_string(), val);
}

#[no_mangle]
pub unsafe extern "C" fn tsac_has_property(
    state: *mut TsacState,
    obj_handle: u64,
    name_handle: u64,
) -> bool {
    let state = &*state;
    let obj_val = state.get_handle(obj_handle);
    let name_val = state.get_handle(name_handle);

    if (obj_val & TAG_TYPE_MASK) != TAG_OBJECT {
        return false;
    }
    let name_ptr = (name_val & PTR_MASK) as *const RcString;
    if name_ptr.is_null() {
        return false;
    }
    let name: &str = &(*name_ptr);

    let obj_ptr = (obj_val & PTR_MASK) as *const RcObject;
    if !obj_ptr.is_null() {
        (*obj_ptr).data.borrow().contains_key(name)
    } else {
        false
    }
}

#[no_mangle]
pub unsafe extern "C" fn tsac_get_property_names(state: *mut TsacState, obj_handle: u64) -> u64 {
    let state = &mut *state;
    let obj_val = state.get_handle(obj_handle);

    if (obj_val & TAG_TYPE_MASK) != TAG_OBJECT {
        return state.alloc_handle(TAG_UNDEFINED);
    }
    let obj_ptr = (obj_val & PTR_MASK) as *const RcObject;
    if obj_ptr.is_null() {
        return state.alloc_handle(TAG_UNDEFINED);
    }

    let keys: Vec<u64> = (*obj_ptr)
        .data
        .borrow()
        .keys()
        .map(|k| alloc_string(k.clone()))
        .collect();
    let arr = alloc_array(keys);
    state.alloc_handle(arr)
}

// ─── FFI: Arrays ────────────────────────────────────────────────────────────

#[no_mangle]
pub unsafe extern "C" fn tsac_create_array(state: *mut TsacState, length: usize) -> u64 {
    let state = &mut *state;
    let vec = vec![TAG_UNDEFINED; length];
    let val = alloc_array(vec);
    state.alloc_handle(val)
}

#[no_mangle]
pub unsafe extern "C" fn tsac_array_size(state: *mut TsacState, handle: u64) -> usize {
    let state = &*state;
    let val = state.get_handle(handle);
    if (val & TAG_TYPE_MASK) != TAG_ARRAY {
        return 0;
    }
    let ptr = (val & PTR_MASK) as *const RcArray;
    if ptr.is_null() {
        return 0;
    }
    (*ptr).data.borrow().len()
}

#[no_mangle]
pub unsafe extern "C" fn tsac_array_get(state: *mut TsacState, handle: u64, index: usize) -> u64 {
    let state = &mut *state;
    let val = state.get_handle(handle);
    if (val & TAG_TYPE_MASK) != TAG_ARRAY {
        return state.alloc_handle(TAG_UNDEFINED);
    }
    let ptr = (val & PTR_MASK) as *const RcArray;
    if ptr.is_null() {
        return state.alloc_handle(TAG_UNDEFINED);
    }
    let result = (*ptr)
        .data
        .borrow()
        .get(index)
        .copied()
        .unwrap_or(TAG_UNDEFINED);
    state.alloc_handle(result)
}

#[no_mangle]
pub unsafe extern "C" fn tsac_array_set(
    state: *mut TsacState,
    handle: u64,
    index: usize,
    value_handle: u64,
) {
    let state = &mut *state;
    let arr_val = state.get_handle(handle);
    let val = state.get_handle(value_handle);
    if (arr_val & TAG_TYPE_MASK) != TAG_ARRAY {
        return;
    }
    let ptr = (arr_val & PTR_MASK) as *const RcArray;
    if ptr.is_null() {
        return;
    }
    let mut arr = (*ptr).data.borrow_mut();
    if index < arr.len() {
        arr[index] = val;
    }
}

// ─── FFI: Handle management ────────────────────────────────────────────────

#[no_mangle]
pub unsafe extern "C" fn tsac_clone_handle(state: *mut TsacState, handle: u64) -> u64 {
    let state = &mut *state;
    let val = state.get_handle(handle);
    state.alloc_handle(val)
}

#[no_mangle]
pub unsafe extern "C" fn tsac_invalidate_handle(state: *mut TsacState, handle: u64) {
    let state = &mut *state;
    state.remove_handle(handle);
}

// ─── FFI: Type checks ──────────────────────────────────────────────────────

#[no_mangle]
pub unsafe extern "C" fn tsac_is_object(state: *mut TsacState, handle: u64) -> bool {
    ((&*state).get_handle(handle) & TAG_TYPE_MASK) == TAG_OBJECT
}

#[no_mangle]
pub unsafe extern "C" fn tsac_is_array(state: *mut TsacState, handle: u64) -> bool {
    ((&*state).get_handle(handle) & TAG_TYPE_MASK) == TAG_ARRAY
}

#[no_mangle]
pub unsafe extern "C" fn tsac_is_function(state: *mut TsacState, handle: u64) -> bool {
    ((&*state).get_handle(handle) & TAG_TYPE_MASK) == TAG_CLOSURE
}

#[no_mangle]
pub unsafe extern "C" fn tsac_is_string(state: *mut TsacState, handle: u64) -> bool {
    ((&*state).get_handle(handle) & TAG_TYPE_MASK) == TAG_STRING
}

// ─── FFI: Value creation ────────────────────────────────────────────────────

#[no_mangle]
pub unsafe extern "C" fn tsac_make_undefined(state: *mut TsacState) -> u64 {
    (&mut *state).alloc_handle(TAG_UNDEFINED)
}

#[no_mangle]
pub unsafe extern "C" fn tsac_make_null(state: *mut TsacState) -> u64 {
    (&mut *state).alloc_handle(TAG_NULL)
}

#[no_mangle]
pub unsafe extern "C" fn tsac_make_bool(state: *mut TsacState, val: bool) -> u64 {
    (&mut *state).alloc_handle(if val { TAG_TRUE } else { TAG_FALSE })
}

#[no_mangle]
pub unsafe extern "C" fn tsac_make_number(state: *mut TsacState, val: f64) -> u64 {
    (&mut *state).alloc_handle(val.to_bits())
}

#[no_mangle]
pub unsafe extern "C" fn tsac_get_number(state: *mut TsacState, handle: u64) -> f64 {
    f64::from_bits((&*state).get_handle(handle))
}

#[no_mangle]
pub unsafe extern "C" fn tsac_get_bool(state: *mut TsacState, handle: u64) -> bool {
    (&*state).get_handle(handle) == TAG_TRUE
}

// ─── FFI: Value type query ──────────────────────────────────────────────────

/// Returns the type code for the value behind a handle.
/// Used by C++ to determine which jsi::Value to construct.
#[no_mangle]
pub unsafe extern "C" fn tsac_get_value_type(state: *mut TsacState, handle: u64) -> u8 {
    let val = (&*state).get_handle(handle);
    let tag = val & TAG_TYPE_MASK;
    match tag {
        _ if val == TAG_NULL => TSAC_TYPE_NULL,
        _ if val == TAG_UNDEFINED => TSAC_TYPE_UNDEFINED,
        _ if val == TAG_TRUE || val == TAG_FALSE => TSAC_TYPE_BOOL,
        _ if tag == TAG_STRING => TSAC_TYPE_STRING,
        _ if tag == TAG_OBJECT => TSAC_TYPE_OBJECT,
        _ if tag == TAG_ARRAY => TSAC_TYPE_ARRAY,
        _ if tag == TAG_CLOSURE => TSAC_TYPE_FUNCTION,
        _ => TSAC_TYPE_NUMBER, // plain f64
    }
}

// ─── FFI: Equality ──────────────────────────────────────────────────────────

#[no_mangle]
pub unsafe extern "C" fn tsac_strict_equals(state: *mut TsacState, a: u64, b: u64) -> bool {
    let state = &*state;
    state.get_handle(a) == state.get_handle(b)
}

// ─── FFI: Host functions ────────────────────────────────────────────────────

/// Register a handle as a host function. C++ stores the actual callback.
#[no_mangle]
pub unsafe extern "C" fn tsac_register_host_function(state: *mut TsacState) -> u64 {
    let state = &mut *state;
    // Create an object handle marked as a host function
    let val = alloc_object(HashMap::new());
    let handle = state.alloc_handle(val);
    state.host_function_handles.insert(handle);
    handle
}

/// Check if a handle is a registered host function.
#[no_mangle]
pub unsafe extern "C" fn tsac_is_host_function(state: *mut TsacState, handle: u64) -> bool {
    (&*state).host_function_handles.contains(&handle)
}

// ─── FFI: Host objects ─────────────────────────────────────────────────────

/// Register a handle as a host object. C++ stores the actual HostObject.
#[no_mangle]
pub unsafe extern "C" fn tsac_register_host_object(state: *mut TsacState) -> u64 {
    let state = &mut *state;
    let val = alloc_object(HashMap::new());
    let handle = state.alloc_handle(val);
    state.host_object_handles.insert(handle);
    handle
}

/// Check if a handle is a registered host object.
#[no_mangle]
pub unsafe extern "C" fn tsac_is_host_object(state: *mut TsacState, handle: u64) -> bool {
    (&*state).host_object_handles.contains(&handle)
}
