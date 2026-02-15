#include "TsacRuntime.h"
#include <stdexcept>
#include <cstring>

namespace tsac {

// ─── Helpers ────────────────────────────────────────────────────────────────

uint64_t TsacRuntime::getHandle(const facebook::jsi::Pointer& p) {
    auto* pv = static_cast<const TsacPointerValue*>(
        *reinterpret_cast<const Runtime::PointerValue* const*>(&p));
    return pv ? pv->handle : 0;
}

facebook::jsi::Value TsacRuntime::handleToValue(uint64_t handle) {
    uint8_t type = tsac_get_value_type(state_, handle);
    switch (type) {
        case TSAC_TYPE_UNDEFINED:
            return facebook::jsi::Value::undefined();
        case TSAC_TYPE_NULL:
            return facebook::jsi::Value::null();
        case TSAC_TYPE_BOOL:
            return facebook::jsi::Value(tsac_get_bool(state_, handle));
        case TSAC_TYPE_NUMBER:
            return facebook::jsi::Value(tsac_get_number(state_, handle));
        case TSAC_TYPE_STRING:
            return facebook::jsi::Value(*this,
                make<facebook::jsi::String>(new TsacPointerValue(state_, handle)));
        case TSAC_TYPE_OBJECT:
        case TSAC_TYPE_ARRAY:
        case TSAC_TYPE_FUNCTION:
            return facebook::jsi::Value(*this,
                make<facebook::jsi::Object>(new TsacPointerValue(state_, handle)));
        default:
            return facebook::jsi::Value::undefined();
    }
}

uint64_t TsacRuntime::valueToHandle(const facebook::jsi::Value& value) {
    if (value.isUndefined()) {
        return tsac_make_undefined(state_);
    } else if (value.isNull()) {
        return tsac_make_null(state_);
    } else if (value.isBool()) {
        return tsac_make_bool(state_, value.getBool());
    } else if (value.isNumber()) {
        return tsac_make_number(state_, value.asNumber());
    } else if (value.isString()) {
        // Clone the handle so ownership stays valid
        return tsac_clone_handle(state_, getHandle(value.asString(*this)));
    } else if (value.isObject()) {
        return tsac_clone_handle(state_, getHandle(value.asObject(*this)));
    }
    return tsac_make_undefined(state_);
}

// ─── Lifecycle ──────────────────────────────────────────────────────────────

TsacRuntime::TsacRuntime() : state_(tsac_runtime_new()) {}

TsacRuntime::~TsacRuntime() {
    tsac_runtime_destroy(state_);
}

// ─── Evaluation ─────────────────────────────────────────────────────────────

facebook::jsi::Value TsacRuntime::evaluateJavaScript(
    const std::shared_ptr<const facebook::jsi::Buffer>& buffer,
    const std::string& sourceURL) {
    uint64_t handle = tsac_runtime_eval(
        state_, buffer->data(), buffer->size(), sourceURL.c_str());
    return handleToValue(handle);
}

std::shared_ptr<const facebook::jsi::PreparedJavaScript>
TsacRuntime::prepareJavaScript(
    const std::shared_ptr<const facebook::jsi::Buffer>& buffer,
    std::string sourceURL) {
    throw std::logic_error("TsacRuntime::prepareJavaScript not yet implemented");
}

facebook::jsi::Value TsacRuntime::evaluatePreparedJavaScript(
    const std::shared_ptr<const facebook::jsi::PreparedJavaScript>& js) {
    throw std::logic_error("TsacRuntime::evaluatePreparedJavaScript not yet implemented");
}

void TsacRuntime::queueMicrotask(const facebook::jsi::Function& callback) {
    // TODO: integrate with microtask queue
}

bool TsacRuntime::drainMicrotasks(int maxMicrotasksHint) {
    return true; // queue is empty
}

// ─── Global ─────────────────────────────────────────────────────────────────

facebook::jsi::Object TsacRuntime::global() {
    uint64_t handle = tsac_runtime_global(state_);
    return make<facebook::jsi::Object>(new TsacPointerValue(state_, handle));
}

std::string TsacRuntime::description() {
    return "TsacRuntime (tsac native compiler)";
}

bool TsacRuntime::isInspectable() {
    return false;
}

// ─── Clone ──────────────────────────────────────────────────────────────────

TsacRuntime::PointerValue* TsacRuntime::cloneSymbol(const Runtime::PointerValue* pv) {
    auto* v = static_cast<const TsacPointerValue*>(pv);
    return new TsacPointerValue(state_, tsac_clone_handle(state_, v->handle));
}

TsacRuntime::PointerValue* TsacRuntime::cloneBigInt(const Runtime::PointerValue* pv) {
    auto* v = static_cast<const TsacPointerValue*>(pv);
    return new TsacPointerValue(state_, tsac_clone_handle(state_, v->handle));
}

TsacRuntime::PointerValue* TsacRuntime::cloneString(const Runtime::PointerValue* pv) {
    auto* v = static_cast<const TsacPointerValue*>(pv);
    return new TsacPointerValue(state_, tsac_clone_handle(state_, v->handle));
}

TsacRuntime::PointerValue* TsacRuntime::cloneObject(const Runtime::PointerValue* pv) {
    auto* v = static_cast<const TsacPointerValue*>(pv);
    return new TsacPointerValue(state_, tsac_clone_handle(state_, v->handle));
}

TsacRuntime::PointerValue* TsacRuntime::clonePropNameID(const Runtime::PointerValue* pv) {
    auto* v = static_cast<const TsacPointerValue*>(pv);
    return new TsacPointerValue(state_, tsac_clone_handle(state_, v->handle));
}

// ─── PropNameID ─────────────────────────────────────────────────────────────

facebook::jsi::PropNameID TsacRuntime::createPropNameIDFromAscii(
    const char* str, size_t length) {
    uint64_t handle = tsac_create_propnameid(
        state_, reinterpret_cast<const uint8_t*>(str), length);
    return make<facebook::jsi::PropNameID>(new TsacPointerValue(state_, handle));
}

facebook::jsi::PropNameID TsacRuntime::createPropNameIDFromUtf8(
    const uint8_t* utf8, size_t length) {
    uint64_t handle = tsac_create_propnameid(state_, utf8, length);
    return make<facebook::jsi::PropNameID>(new TsacPointerValue(state_, handle));
}

facebook::jsi::PropNameID TsacRuntime::createPropNameIDFromString(
    const facebook::jsi::String& str) {
    size_t len = 0;
    uint64_t strHandle = getHandle(str);
    const uint8_t* data = tsac_string_utf8(state_, strHandle, &len);
    uint64_t handle = tsac_create_propnameid(state_, data, len);
    return make<facebook::jsi::PropNameID>(new TsacPointerValue(state_, handle));
}

facebook::jsi::PropNameID TsacRuntime::createPropNameIDFromSymbol(
    const facebook::jsi::Symbol& sym) {
    return createPropNameIDFromAscii("", 0);
}

std::string TsacRuntime::utf8(const facebook::jsi::PropNameID& name) {
    size_t len = 0;
    const uint8_t* data = tsac_propnameid_utf8(state_, getHandle(name), &len);
    if (data && len > 0) {
        return std::string(reinterpret_cast<const char*>(data), len);
    }
    return "";
}

bool TsacRuntime::compare(
    const facebook::jsi::PropNameID& a,
    const facebook::jsi::PropNameID& b) {
    return tsac_propnameid_compare(state_, getHandle(a), getHandle(b));
}

// ─── Symbol ─────────────────────────────────────────────────────────────────

std::string TsacRuntime::symbolToString(const facebook::jsi::Symbol&) {
    return "Symbol()";
}

// ─── BigInt ─────────────────────────────────────────────────────────────────

facebook::jsi::BigInt TsacRuntime::createBigIntFromInt64(int64_t) {
    throw std::logic_error("BigInt not yet supported");
}

facebook::jsi::BigInt TsacRuntime::createBigIntFromUint64(uint64_t) {
    throw std::logic_error("BigInt not yet supported");
}

bool TsacRuntime::bigintIsInt64(const facebook::jsi::BigInt&) { return false; }
bool TsacRuntime::bigintIsUint64(const facebook::jsi::BigInt&) { return false; }
uint64_t TsacRuntime::truncate(const facebook::jsi::BigInt&) { return 0; }

facebook::jsi::String TsacRuntime::bigintToString(const facebook::jsi::BigInt&, int) {
    return createStringFromAscii("0", 1);
}

// ─── String ─────────────────────────────────────────────────────────────────

facebook::jsi::String TsacRuntime::createStringFromAscii(
    const char* str, size_t length) {
    uint64_t handle = tsac_create_string(
        state_, reinterpret_cast<const uint8_t*>(str), length);
    return make<facebook::jsi::String>(new TsacPointerValue(state_, handle));
}

facebook::jsi::String TsacRuntime::createStringFromUtf8(
    const uint8_t* utf8, size_t length) {
    uint64_t handle = tsac_create_string(state_, utf8, length);
    return make<facebook::jsi::String>(new TsacPointerValue(state_, handle));
}

std::string TsacRuntime::utf8(const facebook::jsi::String& str) {
    size_t len = 0;
    const uint8_t* data = tsac_string_utf8(state_, getHandle(str), &len);
    if (data && len > 0) {
        return std::string(reinterpret_cast<const char*>(data), len);
    }
    return "";
}

// ─── Object ─────────────────────────────────────────────────────────────────

facebook::jsi::Object TsacRuntime::createObject() {
    uint64_t handle = tsac_create_object(state_);
    return make<facebook::jsi::Object>(new TsacPointerValue(state_, handle));
}

facebook::jsi::Object TsacRuntime::createObject(
    std::shared_ptr<facebook::jsi::HostObject> ho) {
    uint64_t handle = tsac_register_host_object(state_);
    hostObjects_[handle] = std::move(ho);
    return make<facebook::jsi::Object>(new TsacPointerValue(state_, handle));
}

std::shared_ptr<facebook::jsi::HostObject> TsacRuntime::getHostObject(
    const facebook::jsi::Object& obj) {
    uint64_t handle = getHandle(obj);
    auto it = hostObjects_.find(handle);
    if (it != hostObjects_.end()) {
        return it->second;
    }
    return nullptr;
}

facebook::jsi::HostFunctionType& TsacRuntime::getHostFunction(
    const facebook::jsi::Function& func) {
    uint64_t handle = getHandle(func);
    auto it = hostFunctions_.find(handle);
    if (it != hostFunctions_.end()) {
        return it->second;
    }
    static facebook::jsi::HostFunctionType dummy;
    return dummy;
}

bool TsacRuntime::hasNativeState(const facebook::jsi::Object&) { return false; }

std::shared_ptr<facebook::jsi::NativeState> TsacRuntime::getNativeState(
    const facebook::jsi::Object&) {
    return nullptr;
}

void TsacRuntime::setNativeState(
    const facebook::jsi::Object&,
    std::shared_ptr<facebook::jsi::NativeState>) {}

facebook::jsi::Value TsacRuntime::getProperty(
    const facebook::jsi::Object& obj,
    const facebook::jsi::PropNameID& name) {
    uint64_t handle = getHandle(obj);
    // Check if this is a host object first
    auto hoIt = hostObjects_.find(handle);
    if (hoIt != hostObjects_.end()) {
        return hoIt->second->get(*this, name);
    }
    uint64_t resultHandle = tsac_get_property(state_, handle, getHandle(name));
    return handleToValue(resultHandle);
}

facebook::jsi::Value TsacRuntime::getProperty(
    const facebook::jsi::Object& obj,
    const facebook::jsi::String& name) {
    auto propName = createPropNameIDFromString(name);
    return getProperty(obj, propName);
}

bool TsacRuntime::hasProperty(
    const facebook::jsi::Object& obj,
    const facebook::jsi::PropNameID& name) {
    return tsac_has_property(state_, getHandle(obj), getHandle(name));
}

bool TsacRuntime::hasProperty(
    const facebook::jsi::Object& obj,
    const facebook::jsi::String& name) {
    auto propName = createPropNameIDFromString(name);
    return hasProperty(obj, propName);
}

void TsacRuntime::setPropertyValue(
    const facebook::jsi::Object& obj,
    const facebook::jsi::PropNameID& name,
    const facebook::jsi::Value& value) {
    uint64_t handle = getHandle(obj);
    // Check if this is a host object first
    auto hoIt = hostObjects_.find(handle);
    if (hoIt != hostObjects_.end()) {
        hoIt->second->set(*this, name, value);
        return;
    }
    uint64_t valHandle = valueToHandle(value);
    tsac_set_property(state_, handle, getHandle(name), valHandle);
}

void TsacRuntime::setPropertyValue(
    const facebook::jsi::Object& obj,
    const facebook::jsi::String& name,
    const facebook::jsi::Value& value) {
    auto propName = createPropNameIDFromString(name);
    setPropertyValue(obj, propName, value);
}

bool TsacRuntime::isArray(const facebook::jsi::Object& obj) const {
    return tsac_is_array(const_cast<TsacState*>(state_), getHandle(obj));
}

bool TsacRuntime::isArrayBuffer(const facebook::jsi::Object&) const {
    return false;
}

bool TsacRuntime::isFunction(const facebook::jsi::Object& obj) const {
    return tsac_is_function(const_cast<TsacState*>(state_), getHandle(obj));
}

bool TsacRuntime::isHostObject(const facebook::jsi::Object& obj) const {
    uint64_t handle = getHandle(obj);
    return hostObjects_.count(handle) > 0;
}

bool TsacRuntime::isHostFunction(const facebook::jsi::Function& func) const {
    uint64_t handle = getHandle(func);
    return hostFunctions_.count(handle) > 0;
}

facebook::jsi::Array TsacRuntime::getPropertyNames(
    const facebook::jsi::Object& obj) {
    uint64_t handle = tsac_get_property_names(state_, getHandle(obj));
    return make<facebook::jsi::Object>(new TsacPointerValue(state_, handle))
        .asArray(*this);
}

// ─── WeakObject ─────────────────────────────────────────────────────────────

facebook::jsi::WeakObject TsacRuntime::createWeakObject(
    const facebook::jsi::Object& obj) {
    uint64_t handle = tsac_clone_handle(state_, getHandle(obj));
    return make<facebook::jsi::WeakObject>(new TsacPointerValue(state_, handle));
}

facebook::jsi::Value TsacRuntime::lockWeakObject(
    const facebook::jsi::WeakObject& wo) {
    return handleToValue(tsac_clone_handle(state_, getHandle(wo)));
}

// ─── Array ──────────────────────────────────────────────────────────────────

facebook::jsi::Array TsacRuntime::createArray(size_t length) {
    uint64_t handle = tsac_create_array(state_, length);
    return make<facebook::jsi::Object>(new TsacPointerValue(state_, handle))
        .asArray(*this);
}

facebook::jsi::ArrayBuffer TsacRuntime::createArrayBuffer(
    std::shared_ptr<facebook::jsi::MutableBuffer> buffer) {
    throw std::logic_error("ArrayBuffer not yet supported");
}

size_t TsacRuntime::size(const facebook::jsi::Array& arr) {
    return tsac_array_size(state_, getHandle(arr));
}

size_t TsacRuntime::size(const facebook::jsi::ArrayBuffer&) { return 0; }

uint8_t* TsacRuntime::data(const facebook::jsi::ArrayBuffer&) { return nullptr; }

facebook::jsi::Value TsacRuntime::getValueAtIndex(
    const facebook::jsi::Array& arr, size_t i) {
    uint64_t handle = tsac_array_get(state_, getHandle(arr), i);
    return handleToValue(handle);
}

void TsacRuntime::setValueAtIndexImpl(
    const facebook::jsi::Array& arr, size_t i,
    const facebook::jsi::Value& value) {
    uint64_t valHandle = valueToHandle(value);
    tsac_array_set(state_, getHandle(arr), i, valHandle);
}

// ─── Function ───────────────────────────────────────────────────────────────

facebook::jsi::Function TsacRuntime::createFunctionFromHostFunction(
    const facebook::jsi::PropNameID& name,
    unsigned int paramCount,
    facebook::jsi::HostFunctionType func) {
    // Register a handle in Rust and store the callback in C++
    uint64_t handle = tsac_register_host_function(state_);
    hostFunctions_[handle] = std::move(func);
    return make<facebook::jsi::Object>(new TsacPointerValue(state_, handle))
        .asFunction(*this);
}

facebook::jsi::Value TsacRuntime::call(
    const facebook::jsi::Function& func,
    const facebook::jsi::Value& jsThis,
    const facebook::jsi::Value* args,
    size_t count) {
    uint64_t handle = getHandle(func);

    // Check if this is a host function
    auto it = hostFunctions_.find(handle);
    if (it != hostFunctions_.end()) {
        return it->second(*this, jsThis, args, count);
    }

    // TODO: dispatch to tsac-compiled closures
    return facebook::jsi::Value::undefined();
}

facebook::jsi::Value TsacRuntime::callAsConstructor(
    const facebook::jsi::Function& func,
    const facebook::jsi::Value* args,
    size_t count) {
    // Call with undefined as this
    return call(func, facebook::jsi::Value::undefined(), args, count);
}

// ─── Equality ───────────────────────────────────────────────────────────────

bool TsacRuntime::strictEquals(
    const facebook::jsi::Symbol& a, const facebook::jsi::Symbol& b) const {
    return tsac_strict_equals(const_cast<TsacState*>(state_), getHandle(a), getHandle(b));
}

bool TsacRuntime::strictEquals(
    const facebook::jsi::BigInt& a, const facebook::jsi::BigInt& b) const {
    return tsac_strict_equals(const_cast<TsacState*>(state_), getHandle(a), getHandle(b));
}

bool TsacRuntime::strictEquals(
    const facebook::jsi::String& a, const facebook::jsi::String& b) const {
    return tsac_strict_equals(const_cast<TsacState*>(state_), getHandle(a), getHandle(b));
}

bool TsacRuntime::strictEquals(
    const facebook::jsi::Object& a, const facebook::jsi::Object& b) const {
    return tsac_strict_equals(const_cast<TsacState*>(state_), getHandle(a), getHandle(b));
}

bool TsacRuntime::instanceOf(
    const facebook::jsi::Object&, const facebook::jsi::Function&) {
    return false; // TODO
}

void TsacRuntime::setExternalMemoryPressure(
    const facebook::jsi::Object&, size_t) {}

} // namespace tsac
