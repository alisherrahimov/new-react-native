Pod::Spec.new do |s|
  s.name         = "tsac-jsi"
  s.version      = "0.1.0"
  s.summary      = "tsac JSI Runtime — drop-in Hermes replacement for React Native"
  s.homepage     = "https://github.com/AAlisher/ts-aware"
  s.license      = "MIT"
  s.author       = "Alisher Rahimov"
  s.source       = { :path => "." }
  s.platforms    = { :ios => "15.0" }

  # ─── Build ───────────────────────────────────────────────────────────
  # Pre-build: compile Rust → libtsac_jsi.a via cargo
  s.script_phase = {
    :name => "Build tsac-jsi Rust library",
    :script => <<-SCRIPT
      set -e
      cd "${PODS_TARGET_SRCROOT}/../.."
      export CARGO_TARGET_DIR="${PODS_TARGET_SRCROOT}/target"

      if [ "${PLATFORM_NAME}" = "iphonesimulator" ]; then
        if [ "$(uname -m)" = "arm64" ]; then
          RUST_TARGET="aarch64-apple-ios-sim"
        else
          RUST_TARGET="x86_64-apple-ios"
        fi
      else
        RUST_TARGET="aarch64-apple-ios"
      fi

      cargo build -p tsac-jsi --release --target "${RUST_TARGET}"
      mkdir -p "${PODS_TARGET_SRCROOT}/lib"
      cp "${CARGO_TARGET_DIR}/${RUST_TARGET}/release/libtsac_jsi.a" "${PODS_TARGET_SRCROOT}/lib/"
    SCRIPT
    :execution_position => :before_compile,
  }

  # ─── C++ source files ───────────────────────────────────────────────
  s.source_files = [
    "cpp/**/*.{h,cpp,mm}",
    "jsi-headers/jsi/*.{h,cpp}",
  ]
  s.private_header_files = "jsi-headers/jsi/*.h"

  s.header_mappings_dir = "."
  s.header_dir = "."

  # Include paths
  s.pod_target_xcconfig = {
    "HEADER_SEARCH_PATHS" => [
      "$(PODS_TARGET_SRCROOT)/jsi-headers",
      "$(PODS_TARGET_SRCROOT)/cpp",
    ].join(" "),
    "LIBRARY_SEARCH_PATHS" => "$(PODS_TARGET_SRCROOT)/lib",
    "OTHER_LDFLAGS"        => "-ltsac_jsi -lc++ -lSystem -lresolv",
    "CLANG_CXX_LANGUAGE_STANDARD" => "c++17",
  }

  # Static lib output from Rust
  s.vendored_libraries = "lib/libtsac_jsi.a"
  s.libraries = "c++"

  # React Native dependency for jsi types
  s.dependency "React-jsi"
end
