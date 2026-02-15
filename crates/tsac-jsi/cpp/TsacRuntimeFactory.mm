#include "TsacRuntimeFactory.h"
#include "TsacRuntime.h"

std::unique_ptr<facebook::jsi::Runtime> makeTsacRuntime() {
    return std::make_unique<tsac::TsacRuntime>();
}
