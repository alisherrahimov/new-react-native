#pragma once

#include <jsi/jsi.h>
#include <cstdint>
#include <cstddef>
#include <unordered_map>

// ─── Rust FFI declarations ──────────────────────────────────────────────────

struct TsacState;

extern "C" {
    TsacState* tsac_runtime_new();
    void tsac_runtime_destroy(TsacState* state);
    uint64_t tsac_runtime_eval(TsacState* state, const uint8_t* code, size_t len, const char* url);
    uint64_t tsac_runtime_global(TsacState* state);
    const char* tsac_runtime_description();

    // Strings
    uint64_t tsac_create_string(TsacState* state, const uint8_t* data, size_t len);
    const uint8_t* tsac_string_utf8(TsacState* state, uint64_t handle, size_t* out_len);

    // PropNameID
    uint64_t tsac_create_propnameid(TsacState* state, const uint8_t* data, size_t len);
    const uint8_t* tsac_propnameid_utf8(TsacState* state, uint64_t handle, size_t* out_len);
    bool tsac_propnameid_compare(TsacState* state, uint64_t a, uint64_t b);

    // Objects
    uint64_t tsac_create_object(TsacState* state);
    uint64_t tsac_get_property(TsacState* state, uint64_t obj, uint64_t name);
    void tsac_set_property(TsacState* state, uint64_t obj, uint64_t name, uint64_t val);
    bool tsac_has_property(TsacState* state, uint64_t obj, uint64_t name);
    uint64_t tsac_get_property_names(TsacState* state, uint64_t obj);

    // Arrays
    uint64_t tsac_create_array(TsacState* state, size_t length);
    size_t tsac_array_size(TsacState* state, uint64_t handle);
    uint64_t tsac_array_get(TsacState* state, uint64_t handle, size_t index);
    void tsac_array_set(TsacState* state, uint64_t handle, size_t index, uint64_t val);

    // Handles
    uint64_t tsac_clone_handle(TsacState* state, uint64_t handle);
    void tsac_invalidate_handle(TsacState* state, uint64_t handle);

    // Type checks
    bool tsac_is_object(TsacState* state, uint64_t handle);
    bool tsac_is_array(TsacState* state, uint64_t handle);
    bool tsac_is_function(TsacState* state, uint64_t handle);
    bool tsac_is_string(TsacState* state, uint64_t handle);

    // Values
    uint64_t tsac_make_undefined(TsacState* state);
    uint64_t tsac_make_null(TsacState* state);
    uint64_t tsac_make_bool(TsacState* state, bool val);
    uint64_t tsac_make_number(TsacState* state, double val);
    double tsac_get_number(TsacState* state, uint64_t handle);
    bool tsac_get_bool(TsacState* state, uint64_t handle);

    // Equality
    bool tsac_strict_equals(TsacState* state, uint64_t a, uint64_t b);

    // Value type query
    uint8_t tsac_get_value_type(TsacState* state, uint64_t handle);

    // Host functions
    uint64_t tsac_register_host_function(TsacState* state);
    bool tsac_is_host_function(TsacState* state, uint64_t handle);

    // Host objects
    uint64_t tsac_register_host_object(TsacState* state);
    bool tsac_is_host_object(TsacState* state, uint64_t handle);
}

// Type code constants (must match Rust)
enum TsacValueType : uint8_t {
    TSAC_TYPE_NUMBER    = 0,
    TSAC_TYPE_UNDEFINED = 1,
    TSAC_TYPE_NULL      = 2,
    TSAC_TYPE_BOOL      = 3,
    TSAC_TYPE_STRING    = 4,
    TSAC_TYPE_OBJECT    = 5,
    TSAC_TYPE_ARRAY     = 6,
    TSAC_TYPE_FUNCTION  = 7,
};

namespace tsac {

/// TsacRuntime implements facebook::jsi::Runtime using the tsac native compiler.
class TsacRuntime : public facebook::jsi::Runtime {
public:
    TsacRuntime();
    ~TsacRuntime() override;

    // ─── jsi::Runtime pure virtual methods ──────────────────────────────

    facebook::jsi::Value evaluateJavaScript(
        const std::shared_ptr<const facebook::jsi::Buffer>& buffer,
        const std::string& sourceURL) override;

    std::shared_ptr<const facebook::jsi::PreparedJavaScript> prepareJavaScript(
        const std::shared_ptr<const facebook::jsi::Buffer>& buffer,
        std::string sourceURL) override;

    facebook::jsi::Value evaluatePreparedJavaScript(
        const std::shared_ptr<const facebook::jsi::PreparedJavaScript>& js) override;

    void queueMicrotask(const facebook::jsi::Function& callback) override;
    bool drainMicrotasks(int maxMicrotasksHint = -1) override;

    facebook::jsi::Object global() override;
    std::string description() override;
    bool isInspectable() override;

protected:
    // Clone
    PointerValue* cloneSymbol(const Runtime::PointerValue* pv) override;
    PointerValue* cloneBigInt(const Runtime::PointerValue* pv) override;
    PointerValue* cloneString(const Runtime::PointerValue* pv) override;
    PointerValue* cloneObject(const Runtime::PointerValue* pv) override;
    PointerValue* clonePropNameID(const Runtime::PointerValue* pv) override;

    // PropNameID
    facebook::jsi::PropNameID createPropNameIDFromAscii(const char* str, size_t length) override;
    facebook::jsi::PropNameID createPropNameIDFromUtf8(const uint8_t* utf8, size_t length) override;
    facebook::jsi::PropNameID createPropNameIDFromString(const facebook::jsi::String& str) override;
    facebook::jsi::PropNameID createPropNameIDFromSymbol(const facebook::jsi::Symbol& sym) override;
    std::string utf8(const facebook::jsi::PropNameID&) override;
    bool compare(const facebook::jsi::PropNameID&, const facebook::jsi::PropNameID&) override;

    // Symbol
    std::string symbolToString(const facebook::jsi::Symbol&) override;

    // BigInt
    facebook::jsi::BigInt createBigIntFromInt64(int64_t) override;
    facebook::jsi::BigInt createBigIntFromUint64(uint64_t) override;
    bool bigintIsInt64(const facebook::jsi::BigInt&) override;
    bool bigintIsUint64(const facebook::jsi::BigInt&) override;
    uint64_t truncate(const facebook::jsi::BigInt&) override;
    facebook::jsi::String bigintToString(const facebook::jsi::BigInt&, int) override;

    // String
    facebook::jsi::String createStringFromAscii(const char* str, size_t length) override;
    facebook::jsi::String createStringFromUtf8(const uint8_t* utf8, size_t length) override;
    std::string utf8(const facebook::jsi::String&) override;

    // Object
    facebook::jsi::Object createObject() override;
    facebook::jsi::Object createObject(std::shared_ptr<facebook::jsi::HostObject> ho) override;
    std::shared_ptr<facebook::jsi::HostObject> getHostObject(const facebook::jsi::Object&) override;
    facebook::jsi::HostFunctionType& getHostFunction(const facebook::jsi::Function&) override;

    bool hasNativeState(const facebook::jsi::Object&) override;
    std::shared_ptr<facebook::jsi::NativeState> getNativeState(const facebook::jsi::Object&) override;
    void setNativeState(const facebook::jsi::Object&, std::shared_ptr<facebook::jsi::NativeState>) override;

    facebook::jsi::Value getProperty(const facebook::jsi::Object&, const facebook::jsi::PropNameID& name) override;
    facebook::jsi::Value getProperty(const facebook::jsi::Object&, const facebook::jsi::String& name) override;
    bool hasProperty(const facebook::jsi::Object&, const facebook::jsi::PropNameID& name) override;
    bool hasProperty(const facebook::jsi::Object&, const facebook::jsi::String& name) override;
    void setPropertyValue(const facebook::jsi::Object&, const facebook::jsi::PropNameID& name, const facebook::jsi::Value& value) override;
    void setPropertyValue(const facebook::jsi::Object&, const facebook::jsi::String& name, const facebook::jsi::Value& value) override;

    bool isArray(const facebook::jsi::Object&) const override;
    bool isArrayBuffer(const facebook::jsi::Object&) const override;
    bool isFunction(const facebook::jsi::Object&) const override;
    bool isHostObject(const facebook::jsi::Object&) const override;
    bool isHostFunction(const facebook::jsi::Function&) const override;
    facebook::jsi::Array getPropertyNames(const facebook::jsi::Object&) override;

    // WeakObject
    facebook::jsi::WeakObject createWeakObject(const facebook::jsi::Object&) override;
    facebook::jsi::Value lockWeakObject(const facebook::jsi::WeakObject&) override;

    // Array
    facebook::jsi::Array createArray(size_t length) override;
    facebook::jsi::ArrayBuffer createArrayBuffer(std::shared_ptr<facebook::jsi::MutableBuffer> buffer) override;
    size_t size(const facebook::jsi::Array&) override;
    size_t size(const facebook::jsi::ArrayBuffer&) override;
    uint8_t* data(const facebook::jsi::ArrayBuffer&) override;
    facebook::jsi::Value getValueAtIndex(const facebook::jsi::Array&, size_t i) override;
    void setValueAtIndexImpl(const facebook::jsi::Array&, size_t i, const facebook::jsi::Value& value) override;

    // Function
    facebook::jsi::Function createFunctionFromHostFunction(
        const facebook::jsi::PropNameID& name,
        unsigned int paramCount,
        facebook::jsi::HostFunctionType func) override;
    facebook::jsi::Value call(
        const facebook::jsi::Function&,
        const facebook::jsi::Value& jsThis,
        const facebook::jsi::Value* args,
        size_t count) override;
    facebook::jsi::Value callAsConstructor(
        const facebook::jsi::Function&,
        const facebook::jsi::Value* args,
        size_t count) override;

    // Equality
    bool strictEquals(const facebook::jsi::Symbol& a, const facebook::jsi::Symbol& b) const override;
    bool strictEquals(const facebook::jsi::BigInt& a, const facebook::jsi::BigInt& b) const override;
    bool strictEquals(const facebook::jsi::String& a, const facebook::jsi::String& b) const override;
    bool strictEquals(const facebook::jsi::Object& a, const facebook::jsi::Object& b) const override;

    bool instanceOf(const facebook::jsi::Object& o, const facebook::jsi::Function& f) override;

    void setExternalMemoryPressure(const facebook::jsi::Object& obj, size_t amount) override;

private:
    TsacState* state_;

    /// Host function storage: handle → HostFunctionType
    std::unordered_map<uint64_t, facebook::jsi::HostFunctionType> hostFunctions_;

    /// Host object storage: handle → shared_ptr<HostObject>
    std::unordered_map<uint64_t, std::shared_ptr<facebook::jsi::HostObject>> hostObjects_;

    /// Our PointerValue impl: stores a handle ID
    struct TsacPointerValue : public Runtime::PointerValue {
        TsacState* state;
        uint64_t handle;

        TsacPointerValue(TsacState* s, uint64_t h) : state(s), handle(h) {}
        void invalidate() noexcept override {
            tsac_invalidate_handle(state, handle);
            delete this;
        }
    };

    /// Extract handle from a jsi Pointer
    static uint64_t getHandle(const facebook::jsi::Pointer& p);

    /// Convert a Rust handle to a jsi::Value based on its type
    facebook::jsi::Value handleToValue(uint64_t handle);

    /// Convert a jsi::Value to a Rust handle
    uint64_t valueToHandle(const facebook::jsi::Value& value);
};

} // namespace tsac
