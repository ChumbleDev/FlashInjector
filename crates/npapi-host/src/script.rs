//! NPRuntime: how an NPAPI plugin and its page script each other.
//!
//! Page objects reach the plugin as `NPObject`s that forward to a
//! [`ScriptProvider`], the same interface the PPAPI host uses. Everything here
//! runs on the plugin's thread; other threads find no page.

use std::cell::{OnceCell, RefCell};
use std::collections::HashMap;
use std::ffi::{c_char, c_void, CStr};
use std::ptr::null_mut;

use player_ui_traits::{JsValue, ScriptProvider};

use crate::browser::{self, Identifier};
use crate::ffi::{NPNetscapeFuncs, NPP_t};
use crate::trace;

const VOID: u32 = 0;
const NULL: u32 = 1;
const BOOL: u32 = 2;
const INT32: u32 = 3;
const DOUBLE: u32 = 4;
const STRING: u32 = 5;
const OBJECT: u32 = 6;

#[repr(C)]
#[derive(Clone, Copy)]
struct NPString {
    chars: *const c_char,
    length: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
union Data {
    boolean: bool,
    int: i32,
    double: f64,
    string: NPString,
    object: *mut NPObject,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct NPVariant {
    kind: u32,
    data: Data,
}

#[repr(C)]
pub struct NPObject {
    class: *const NPClass,
    references: u32,
}

type Name = *const Identifier;

#[repr(C)]
pub(crate) struct NPClass {
    version: u32,
    allocate: Option<unsafe extern "C" fn(*mut NPP_t, *const NPClass) -> *mut NPObject>,
    deallocate: Option<unsafe extern "C" fn(*mut NPObject)>,
    invalidate: Option<unsafe extern "C" fn(*mut NPObject)>,
    has_method: Option<unsafe extern "C" fn(*mut NPObject, Name) -> bool>,
    invoke: Option<unsafe extern "C" fn(*mut NPObject, Name, *const NPVariant, u32, *mut NPVariant) -> bool>,
    invoke_default: Option<unsafe extern "C" fn(*mut NPObject, *const NPVariant, u32, *mut NPVariant) -> bool>,
    has_property: Option<unsafe extern "C" fn(*mut NPObject, Name) -> bool>,
    get_property: Option<unsafe extern "C" fn(*mut NPObject, Name, *mut NPVariant) -> bool>,
    set_property: Option<unsafe extern "C" fn(*mut NPObject, Name, *const NPVariant) -> bool>,
    remove_property: Option<unsafe extern "C" fn(*mut NPObject, Name) -> bool>,
    enumerate: Option<unsafe extern "C" fn(*mut NPObject, *mut *mut Name, *mut u32) -> bool>,
    construct: Option<unsafe extern "C" fn(*mut NPObject, *const NPVariant, u32, *mut NPVariant) -> bool>,
}

thread_local! {
    static PAGE: OnceCell<Box<dyn ScriptProvider>> = const { OnceCell::new() };
    /// Wrappers alive per page object, so the page forgets it after the last.
    static WRAPPERS: RefCell<HashMap<u64, u32>> = RefCell::new(HashMap::new());
}

/// Give plugins on this thread a page to script.
pub fn set_page(page: Box<dyn ScriptProvider>) {
    PAGE.with(|cell| {
        let _ = cell.set(page);
    });
}

fn with_page<T>(f: impl FnOnce(&dyn ScriptProvider) -> T) -> Option<T> {
    PAGE.with(|cell| cell.get().map(|page| f(page.as_ref())))
}

// ---------------------------------------------------------------------------
// Page objects
// ---------------------------------------------------------------------------

#[repr(C)]
struct PageObject {
    base: NPObject,
    id: u64,
}

fn wrap(id: u64) -> *mut NPObject {
    WRAPPERS.with_borrow_mut(|all| *all.entry(id).or_insert(0) += 1);
    let object = Box::new(PageObject { base: NPObject { class: &PAGE_CLASS, references: 1 }, id });
    Box::into_raw(object).cast()
}

/// The page's `window`, retained, or null without a page.
pub(crate) fn window_object() -> *mut NPObject {
    object_from(with_page(|page| page.get_window_object()))
}

/// The `<embed>` or `<object>` the plugin belongs to, retained.
pub(crate) fn element_object() -> *mut NPObject {
    object_from(with_page(|page| page.get_owner_element()))
}

fn object_from(value: Option<JsValue>) -> *mut NPObject {
    match value {
        Some(JsValue::Object(id)) => wrap(id),
        _ => null_mut(),
    }
}

/// # Safety
/// `object` must be a `PageObject`, which the class guarantees.
unsafe fn page_id(object: *mut NPObject) -> u64 {
    unsafe { (*object.cast::<PageObject>()).id }
}

unsafe extern "C" fn page_deallocate(object: *mut NPObject) {
    let id = unsafe { page_id(object) };
    drop(unsafe { Box::from_raw(object.cast::<PageObject>()) });
    let last = WRAPPERS.with_borrow_mut(|all| match all.get_mut(&id) {
        Some(count) if *count > 1 => {
            *count -= 1;
            false
        }
        _ => all.remove(&id).is_some(),
    });
    if last && id != 0 {
        with_page(|page| page.release_object(id));
    }
}

/// Page property names are strings; array indices arrive as numbers.
unsafe fn text_of(name: Name) -> String {
    match unsafe { &*name } {
        Identifier::Name(name) => name.to_string_lossy().into_owned(),
        Identifier::Number(number) => number.to_string(),
    }
}

unsafe extern "C" fn page_has_method(object: *mut NPObject, name: Name) -> bool {
    let (id, name) = unsafe { (page_id(object), text_of(name)) };
    with_page(|page| page.has_method(id, &name)).unwrap_or(false)
}

unsafe extern "C" fn page_has_property(object: *mut NPObject, name: Name) -> bool {
    let (id, name) = unsafe { (page_id(object), text_of(name)) };
    with_page(|page| page.has_property(id, &name)).unwrap_or(false)
}

unsafe extern "C" fn page_get_property(object: *mut NPObject, name: Name, out: *mut NPVariant) -> bool {
    let (id, name) = unsafe { (page_id(object), text_of(name)) };
    let value = with_page(|page| page.get_property(id, &name));
    unsafe { give(value.map(Ok), out) }
}

unsafe extern "C" fn page_set_property(object: *mut NPObject, name: Name, value: *const NPVariant) -> bool {
    let (id, name, value) = unsafe { (page_id(object), text_of(name), read(&*value)) };
    with_page(|page| page.set_property(id, &name, &value)).is_some()
}

unsafe extern "C" fn page_remove_property(object: *mut NPObject, name: Name) -> bool {
    let (id, name) = unsafe { (page_id(object), text_of(name)) };
    with_page(|page| page.remove_property(id, &name)).is_some()
}

unsafe extern "C" fn page_invoke(
    object: *mut NPObject,
    name: Name,
    args: *const NPVariant,
    count: u32,
    out: *mut NPVariant,
) -> bool {
    let (id, name, args) = unsafe { (page_id(object), text_of(name), read_all(args, count)) };
    unsafe { give(with_page(|page| page.call_method(id, &name, &args)), out) }
}

unsafe extern "C" fn page_invoke_default(
    object: *mut NPObject,
    args: *const NPVariant,
    count: u32,
    out: *mut NPVariant,
) -> bool {
    let (id, args) = unsafe { (page_id(object), read_all(args, count)) };
    unsafe { give(with_page(|page| page.call(id, &args)), out) }
}

unsafe extern "C" fn page_construct(
    object: *mut NPObject,
    args: *const NPVariant,
    count: u32,
    out: *mut NPVariant,
) -> bool {
    let (id, args) = unsafe { (page_id(object), read_all(args, count)) };
    unsafe { give(with_page(|page| page.construct(id, &args)), out) }
}

unsafe extern "C" fn page_enumerate(object: *mut NPObject, names: *mut *mut Name, count: *mut u32) -> bool {
    let id = unsafe { page_id(object) };
    let Some(all) = with_page(|page| page.get_all_property_names(id)) else {
        return false;
    };
    unsafe {
        let list = browser::mem_alloc((all.len() * size_of::<Name>()) as u32).cast::<Name>();
        for (i, name) in all.iter().enumerate() {
            *list.add(i) = browser::name_identifier(name).cast();
        }
        *names = list;
        *count = all.len() as u32;
    }
    true
}

static PAGE_CLASS: NPClass = NPClass {
    version: 3,
    allocate: None,
    deallocate: Some(page_deallocate),
    invalidate: None,
    has_method: Some(page_has_method),
    invoke: Some(page_invoke),
    invoke_default: Some(page_invoke_default),
    has_property: Some(page_has_property),
    get_property: Some(page_get_property),
    set_property: Some(page_set_property),
    remove_property: Some(page_remove_property),
    enumerate: Some(page_enumerate),
    construct: Some(page_construct),
};

// ---------------------------------------------------------------------------
// Values
// ---------------------------------------------------------------------------

fn void() -> NPVariant {
    NPVariant { kind: VOID, data: Data { int: 0 } }
}

/// A plugin's value as the page sees it. The plugin's own objects cannot be
/// handed to the page, so they arrive as `undefined`.
unsafe fn read(value: &NPVariant) -> JsValue {
    unsafe {
        match value.kind {
            NULL => JsValue::Null,
            BOOL => JsValue::Bool(value.data.boolean),
            INT32 => JsValue::Int(value.data.int),
            DOUBLE => JsValue::Double(value.data.double),
            STRING => JsValue::String(read_string(value.data.string)),
            OBJECT if std::ptr::eq((*value.data.object).class, &PAGE_CLASS) => {
                JsValue::Object(page_id(value.data.object))
            }
            _ => JsValue::Undefined,
        }
    }
}

unsafe fn read_string(string: NPString) -> String {
    if string.chars.is_null() {
        return String::new();
    }
    let bytes = unsafe { std::slice::from_raw_parts(string.chars.cast::<u8>(), string.length as usize) };
    String::from_utf8_lossy(bytes).into_owned()
}

unsafe fn read_all(args: *const NPVariant, count: u32) -> Vec<JsValue> {
    if args.is_null() {
        return Vec::new();
    }
    unsafe { std::slice::from_raw_parts(args, count as usize).iter().map(|v| read(v)).collect() }
}

/// A string variant in plugin-owned memory.
fn string_value(text: &str) -> NPVariant {
    let length = text.len() as u32;
    let chars = unsafe {
        let copy = browser::mem_alloc(length + 1).cast::<u8>();
        std::ptr::copy_nonoverlapping(text.as_ptr(), copy, text.len());
        copy.cast::<c_char>()
    };
    NPVariant { kind: STRING, data: Data { string: NPString { chars, length } } }
}

fn value_of(value: &JsValue) -> NPVariant {
    let (kind, data) = match value {
        JsValue::Undefined => return void(),
        JsValue::Null => (NULL, Data { int: 0 }),
        JsValue::Bool(b) => (BOOL, Data { boolean: *b }),
        JsValue::Int(i) => (INT32, Data { int: *i }),
        JsValue::Double(d) => (DOUBLE, Data { double: *d }),
        JsValue::String(s) => return string_value(s),
        JsValue::Object(id) => (OBJECT, Data { object: wrap(*id) }),
    };
    NPVariant { kind, data }
}

/// Store a page result for the plugin. False if there was none.
unsafe fn give(result: Option<Result<JsValue, String>>, out: *mut NPVariant) -> bool {
    let (value, ok) = match result {
        Some(Ok(value)) => (value_of(&value), true),
        Some(Err(error)) => {
            trace!("page script error: {error}");
            (void(), false)
        }
        None => (void(), false),
    };
    unsafe { *out = value };
    ok
}

/// Run a `javascript:` address on the page. Returns its value as text.
pub(crate) fn run_script(script: &str) -> Option<String> {
    match with_page(|page| page.execute_script(script))?.ok()? {
        JsValue::String(s) => Some(s),
        JsValue::Int(i) => Some(i.to_string()),
        JsValue::Double(d) => Some(d.to_string()),
        JsValue::Bool(b) => Some(b.to_string()),
        _ => Some(String::new()),
    }
}

// ---------------------------------------------------------------------------
// NPN_* functions. These work on the plugin's objects and the page's alike.
// ---------------------------------------------------------------------------

unsafe extern "C" fn create_object(npp: *mut NPP_t, class: *const NPClass) -> *mut NPObject {
    if class.is_null() {
        return null_mut();
    }
    unsafe {
        let object = match (*class).allocate {
            Some(allocate) => allocate(npp, class),
            None => browser::mem_alloc(size_of::<NPObject>() as u32).cast(),
        };
        if !object.is_null() {
            (*object).class = class;
            (*object).references = 1;
        }
        object
    }
}

pub(crate) unsafe extern "C" fn retain_object(object: *mut NPObject) -> *mut NPObject {
    if !object.is_null() {
        unsafe { (*object).references += 1 };
    }
    object
}

pub(crate) unsafe extern "C" fn release_object(object: *mut NPObject) {
    if object.is_null() {
        return;
    }
    unsafe {
        (*object).references = (*object).references.saturating_sub(1);
        if (*object).references == 0 {
            match (*(*object).class).deallocate {
                Some(deallocate) => deallocate(object),
                None => browser::mem_free(object.cast()),
            }
        }
    }
}

/// Call `object->class->member(object, ...)`, false if the class lacks it.
macro_rules! forward {
    ($object:ident, $member:ident($($arg:expr),*)) => {{
        if $object.is_null() {
            return false;
        }
        match unsafe { (*(*$object).class).$member } {
            Some(f) => unsafe { f($object, $($arg),*) },
            None => false,
        }
    }};
}

unsafe extern "C" fn invoke(
    _: *mut NPP_t,
    object: *mut NPObject,
    name: Name,
    args: *const NPVariant,
    count: u32,
    out: *mut NPVariant,
) -> bool {
    unsafe { *out = void() };
    forward!(object, invoke(name, args, count, out))
}

unsafe extern "C" fn invoke_default(
    _: *mut NPP_t,
    object: *mut NPObject,
    args: *const NPVariant,
    count: u32,
    out: *mut NPVariant,
) -> bool {
    unsafe { *out = void() };
    forward!(object, invoke_default(args, count, out))
}

unsafe extern "C" fn construct(
    _: *mut NPP_t,
    object: *mut NPObject,
    args: *const NPVariant,
    count: u32,
    out: *mut NPVariant,
) -> bool {
    unsafe { *out = void() };
    forward!(object, construct(args, count, out))
}

unsafe extern "C" fn get_property(_: *mut NPP_t, object: *mut NPObject, name: Name, out: *mut NPVariant) -> bool {
    unsafe { *out = void() };
    forward!(object, get_property(name, out))
}

unsafe extern "C" fn set_property(_: *mut NPP_t, object: *mut NPObject, name: Name, value: *const NPVariant) -> bool {
    forward!(object, set_property(name, value))
}

unsafe extern "C" fn remove_property(_: *mut NPP_t, object: *mut NPObject, name: Name) -> bool {
    forward!(object, remove_property(name))
}

unsafe extern "C" fn has_property(_: *mut NPP_t, object: *mut NPObject, name: Name) -> bool {
    forward!(object, has_property(name))
}

unsafe extern "C" fn has_method(_: *mut NPP_t, object: *mut NPObject, name: Name) -> bool {
    forward!(object, has_method(name))
}

unsafe extern "C" fn enumerate(_: *mut NPP_t, object: *mut NPObject, names: *mut *mut Name, count: *mut u32) -> bool {
    forward!(object, enumerate(names, count))
}

unsafe extern "C" fn evaluate(_: *mut NPP_t, _: *mut NPObject, script: *const NPString, out: *mut NPVariant) -> bool {
    let script = unsafe { read_string(*script) };
    trace!("NPN_Evaluate: {script:.200}");
    unsafe { give(with_page(|page| page.execute_script(&script)), out) }
}

unsafe extern "C" fn release_variant(value: *mut NPVariant) {
    unsafe {
        match (*value).kind {
            STRING => browser::mem_free((*value).data.string.chars.cast_mut().cast()),
            OBJECT => release_object((*value).data.object),
            _ => {}
        }
        *value = void();
    }
}

unsafe extern "C" fn set_exception(_: *mut NPObject, message: *const c_char) {
    if !message.is_null() {
        trace!("plugin exception: {}", unsafe { CStr::from_ptr(message) }.to_string_lossy());
    }
}

/// Fill in the NPRuntime slots, in `npfunctions.h` order.
pub(crate) fn install(table: &mut NPNetscapeFuncs) {
    let slots: [(usize, *const c_void); 14] = [
        (27, create_object as *const c_void),
        (28, retain_object as *const c_void),
        (29, release_object as *const c_void),
        (30, invoke as *const c_void),
        (31, invoke_default as *const c_void),
        (32, evaluate as *const c_void),
        (33, get_property as *const c_void),
        (34, set_property as *const c_void),
        (35, remove_property as *const c_void),
        (36, has_property as *const c_void),
        (37, has_method as *const c_void),
        (38, release_variant as *const c_void),
        (39, set_exception as *const c_void),
        (42, enumerate as *const c_void),
    ];
    for (slot, function) in slots {
        table.functions[slot] = function;
    }
    table.functions[44] = construct as *const c_void;
}

// ---------------------------------------------------------------------------
// The plugin's own scriptable object
// ---------------------------------------------------------------------------

/// Call `name(argument)` on a plugin object. Its result is discarded.
///
/// # Safety
/// `object` must be a live `NPObject`.
pub(crate) unsafe fn call_with_string(object: *mut NPObject, name: &str, argument: &str) -> bool {
    let identifier = browser::name_identifier(name).cast::<Identifier>();
    let mut argument = string_value(argument);
    let mut result = void();
    unsafe {
        let ok = invoke(null_mut(), object, identifier, &argument, 1, &mut result);
        release_variant(&mut argument);
        release_variant(&mut result);
        ok
    }
}
