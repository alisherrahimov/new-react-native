#pragma once

#include <jsi/jsi.h>
#include <memory>

namespace tsac {
class TsacRuntime;
}

/// Creates a new TsacRuntime instance.
/// Use this in your React Native app's AppDelegate to replace Hermes:
///
///   #import "TsacRuntimeFactory.h"
///
///   - (std::unique_ptr<facebook::jsi::Runtime>)createJSRuntimeFactory {
///       return tsac::makeTsacRuntime();
///   }
///
std::unique_ptr<facebook::jsi::Runtime> makeTsacRuntime();
