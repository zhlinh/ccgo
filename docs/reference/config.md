# CCGO.toml Configuration Reference

> Version: v3.1.0 | Updated: 2026-01-21

This document provides a complete reference for the `CCGO.toml` configuration file, which controls all aspects of your C++ cross-platform project in CCGO.

## Table of Contents

1. [Overview](#overview)
2. [File Structure](#file-structure)
3. [Package Section](#package-section)
4. [Workspace Section](#workspace-section)
5. [Dependencies](#dependencies)
6. [Features](#features)
7. [Build Configuration](#build-configuration)
8. [Platform Configurations](#platform-configurations)
9. [Binary and Example Targets](#binary-and-example-targets)
10. [Publishing Configuration](#publishing-configuration)
11. [Complete Examples](#complete-examples)

---

## Overview

CCGO uses a TOML-based configuration file similar to Cargo.toml for Rust projects. The `CCGO.toml` file should be placed in your project's root directory.

### Basic Requirements

Every `CCGO.toml` must contain **at least one** of the following:
- `[package]` section - for a single package/library
- `[workspace]` section - for managing multiple related packages

A configuration can have both sections (workspace root that is also a package).

---

## File Structure

### Minimal Package Configuration

```toml
[package]
name = "mylib"
version = "1.0.0"
```

### Minimal Workspace Configuration

```toml
[workspace]
members = ["core", "utils"]
```

---

## Package Section

The `[package]` section defines metadata for a single package.

### Fields

| Field | Type | Required | Description |
|-------|------|----------|-------------|
| `name` | string | **Yes** | Package name (must be valid C++ identifier) |
| `version` | string | **Yes** | Semantic version (e.g., "1.0.0") |
| `description` | string | No | Brief description of the package |
| `authors` | array[string] | No | List of authors |
| `license` | string | No | SPDX license identifier (e.g., "MIT", "Apache-2.0") |
| `repository` | string | No | Git repository URL |

### Example

```toml
[package]
name = "mylib"
version = "1.2.3"
description = "My awesome C++ library"
authors = ["John Doe <john@example.com>", "Jane Smith"]
license = "MIT"
repository = "https://github.com/user/mylib"
```

### Legacy Alias

For backward compatibility, `[project]` is accepted as an alias for `[package]`:

```toml
[project]  # Treated the same as [package]
name = "mylib"
version = "1.0.0"
```

---

## Workspace Section

The `[workspace]` section enables managing multiple related packages together.

### Fields

| Field | Type | Required | Description |
|-------|------|----------|-------------|
| `members` | array[string] | **Yes** | Workspace member paths (supports glob patterns) |
| `exclude` | array[string] | No | Paths to exclude from membership |
| `resolver` | string | No | Dependency resolver version ("1" or "2", default: "1") |
| `default_members` | array[string] | No | Default members for workspace commands |

### Workspace Dependencies

Workspace-level dependencies can be defined and inherited by members:

```toml
[[workspace.dependencies]]
name = "fmt"
version = "^10.0"
git = "https://github.com/fmtlib/fmt.git"
```

### Member Path Patterns

The `members` array supports glob patterns:

```toml
[workspace]
members = [
    "core",              # Exact path
    "utils",             # Exact path
    "app/*",        # All direct subdirectories
    "plugins/**"         # All subdirectories recursively
]
exclude = ["app/deprecated"]
```

### Resolver Versions

- **"1"** (default): Legacy resolver
- **"2"**: New resolver with better feature unification and conflict resolution

### Complete Workspace Example

```toml
[workspace]
members = ["core", "utils", "app/*"]
exclude = ["app/old"]
resolver = "2"
default_members = ["core", "utils"]

[[workspace.dependencies]]
name = "fmt"
version = "^10.0"
git = "https://github.com/fmtlib/fmt.git"
features = ["std"]

[[workspace.dependencies]]
name = "spdlog"
version = "^1.12"
```

### Workspace Member Inheritance

Members can inherit dependencies from the workspace:

**Workspace root (CCGO.toml):**
```toml
[workspace]
members = ["core"]

[[workspace.dependencies]]
name = "fmt"
version = "^10.0"
git = "https://github.com/fmtlib/fmt.git"
features = ["std"]
```

**Member (core/CCGO.toml):**
```toml
[package]
name = "mylib-core"
version = "1.0.0"

[[dependencies]]
name = "fmt"
workspace = true           # Inherit from workspace
features = ["extra"]       # Add extra features (merged with workspace features)
```

After resolution, the member's fmt dependency will have:
- `version = "^10.0"` (from workspace)
- `git = "..."` (from workspace)
- `features = ["std", "extra"]` (merged)

---

## Dependencies

Dependencies are defined as an array of tables using `[[dependencies]]`.

### Dependency Sources

CCGO supports multiple dependency sources:

#### 1. Version-Based Dependencies (Future)

```toml
[[dependencies]]
name = "fmt"
version = "^10.0"  # Semantic version requirement
```

#### 2. Git Dependencies

```toml
[[dependencies]]
name = "spdlog"
version = "^1.12"
git = "https://github.com/gabime/spdlog.git"
branch = "v1.x"    # Optional: specific branch
```

```toml
[[dependencies]]
name = "json"
version = "^3.11"
git = "https://github.com/nlohmann/json.git"
tag = "v3.11.2"    # Optional: specific tag
```

```toml
[[dependencies]]
name = "pinned"
version = "1.0.0"
git = "https://github.com/user/pinned.git"
rev = "abc123"     # Optional: specific commit hash
```

#### 3. Path Dependencies

```toml
[[dependencies]]
name = "local-utils"
version = "1.0.0"
path = "../utils"  # Relative or absolute path
```

### Dependency Fields

| Field | Type | Required | Description |
|-------|------|----------|-------------|
| `name` | string | **Yes** | Dependency name |
| `version` | string | Conditional | Version requirement (required unless `workspace = true`) |
| `git` | string | No | Git repository URL |
| `branch` | string | No | Git branch name |
| `tag` | string | No | Git tag |
| `rev` | string | No | Git revision (commit hash) |
| `path` | string | No | Local file path |
| `optional` | boolean | No | Whether dependency is optional (default: false) |
| `features` | array[string] | No | Features to enable for this dependency |
| `default_features` | boolean | No | Whether to enable default features (default: true) |
| `workspace` | boolean | No | Inherit from workspace dependencies (default: false) |

### Version Requirements

CCGO supports semantic versioning ranges:

| Syntax | Meaning | Example |
|--------|---------|---------|
| `^1.2.3` | Compatible with 1.2.3 (>=1.2.3, <2.0.0) | `^10.0` |
| `~1.2.3` | Reasonably close to 1.2.3 (>=1.2.3, <1.3.0) | `~1.12.0` |
| `>=1.2.3` | Greater than or equal | `>=1.0,<2.0` |
| `1.2.*` | Wildcard versions | `1.*` |
| `1.2.3` | Exact version | `10.2.1` |

### Optional Dependencies

Optional dependencies are only included when enabled by a feature:

```toml
[[dependencies]]
name = "http-client"
version = "^1.0"
optional = true  # Only included when feature enables it

[features]
networking = ["http-client"]  # Feature that enables optional dependency
```

### Dependency Features

Enable specific features of a dependency:

```toml
[[dependencies]]
name = "serde"
version = "^1.0"
features = ["derive", "std"]
default_features = false  # Disable default features
```

### Workspace Dependency Inheritance

Members can inherit dependencies from the workspace:

```toml
[[dependencies]]
name = "fmt"
workspace = true              # Required: inherit from workspace
features = ["extra-feature"]  # Optional: add additional features
```

### Complete Dependencies Example

```toml
# Regular dependency from git
[[dependencies]]
name = "fmt"
version = "^10.0"
git = "https://github.com/fmtlib/fmt.git"
tag = "10.2.1"

# Local path dependency
[[dependencies]]
name = "utils"
version = "1.0.0"
path = "../shared/utils"

# Optional dependency for a feature
[[dependencies]]
name = "openssl"
version = "^1.1"
optional = true

# Dependency with features
[[dependencies]]
name = "spdlog"
version = "^1.12"
features = ["std", "fmt_external"]
default_features = false

# Workspace-inherited dependency
[[dependencies]]
name = "googletest"
workspace = true
```

---

## Features

The `[features]` section defines conditional compilation and optional dependencies.

### Default Features

```toml
[features]
default = ["std"]  # Features enabled by default
```

### Feature Definitions

Features can depend on:
1. Other features
2. Optional dependency names
3. Dependency feature syntax (`dep/feature`)

```toml
[features]
default = ["std"]
std = []                           # Empty feature (just a flag)
networking = ["http-client"]       # Enables optional dependency
advanced = ["networking", "async"] # Depends on other features
full = ["networking", "advanced"]  # Transitive dependencies
derive = ["serde/derive"]          # Enables feature in a dependency
```

### Feature Resolution

Features are resolved recursively:

```toml
[features]
default = ["std"]
std = []
networking = ["http-client"]
advanced = ["networking"]  # Also enables "http-client"
full = ["advanced"]        # Enables "advanced", "networking", and "http-client"
```

### Using Features

#### Enable features during build:

```bash
ccgo build android --features networking,advanced
```

#### Disable default features:

```bash
ccgo build ios --no-default-features
```

#### Enable specific features without defaults:

```bash
ccgo build linux --no-default-features --features networking
```

### Complete Features Example

```toml
[features]
default = ["std"]
std = []
networking = ["http-client", "tls"]
async = ["async-runtime"]
full = ["networking", "async", "logging"]
logging = ["spdlog-dep"]

# Optional dependencies enabled by features
[[dependencies]]
name = "http-client"
version = "^1.0"
optional = true

[[dependencies]]
name = "async-runtime"
version = "^2.0"
optional = true

[[dependencies]]
name = "spdlog-dep"
version = "^1.12"
optional = true

# Dependency feature syntax
[[dependencies]]
name = "serde"
version = "^1.0"

# Feature can enable serde's derive feature
[features]
derive = ["serde/derive"]
```

---

## Build Configuration

The `[build]` section configures build system behavior.

### Fields

| Field | Type | Required | Description |
|-------|------|----------|-------------|
| `parallel` | boolean | No | Enable parallel builds (default: false) |
| `jobs` | integer | No | Number of parallel jobs |
| `symbol_visibility` | boolean | No | Symbol visibility (default: false for hidden) |
| `submodule_deps` | table | No | Submodule internal dependencies for shared linking |

### Example

```toml
[build]
parallel = true
jobs = 4
symbol_visibility = false  # Hidden by default

# For projects with multiple submodules/components
[build.submodule_deps]
api = ["base"]           # API depends on base
feature = ["base", "core"]  # Feature depends on base and core
```

The `submodule_deps` maps to the `CCGO_CONFIG_DEPS_MAP` CMake variable for shared library linking.

---

## Platform Configurations

Platform-specific configurations are defined under `[platforms.<platform>]`.

### Supported Platforms

- `android`
- `ios`
- `macos`
- `windows`
- `linux`
- `ohos` (OpenHarmony)

### Android Configuration

```toml
[platforms.android]
min_sdk = 21                        # Minimum SDK version
architectures = [                    # Target architectures
    "armeabi-v7a",
    "arm64-v8a",
    "x86_64"
]
```

### iOS Configuration

```toml
[platforms.ios]
min_version = "13.0"  # Minimum iOS deployment target
```

### macOS Configuration

```toml
[platforms.macos]
min_version = "10.15"  # Minimum macOS deployment target
```

### Windows Configuration

```toml
[platforms.windows]
toolchain = "all"   # all, msvc, or mingw
```

Toolchain options:
- `"all"`: Build with both MSVC and MinGW (default)
- `"msvc"`: MSVC only
- `"mingw"`: MinGW only

### Linux Configuration

```toml
[platforms.linux]
architectures = ["x86_64", "aarch64"]
```

### OpenHarmony (OHOS) Configuration

```toml
[platforms.ohos]
min_api = 9                          # Minimum API level
architectures = [
    "armeabi-v7a",
    "arm64-v8a"
]
```

### Complete Platform Example

```toml
[platforms.android]
min_sdk = 21
architectures = ["arm64-v8a", "x86_64"]

[platforms.ios]
min_version = "13.0"

[platforms.macos]
min_version = "10.15"

[platforms.windows]
toolchain = "all"

[platforms.linux]
architectures = ["x86_64"]

[platforms.ohos]
min_api = 9
architectures = ["arm64-v8a"]
```

---

## Binary and Example Targets

### Binary Targets

Define executable binaries with `[[bin]]`:

```toml
[[bin]]
name = "my-cli"              # Binary name
path = "src/bin/cli.cpp"     # Path to main source file

[[bin]]
name = "my-server"
path = "src/bin/server.cpp"
```

Run binaries with:
```bash
ccgo run --bin my-cli
ccgo run --bin my-server -- --help
```

### Application Targets

`ccgo run --app <name>` is the unified entry for standalone C++ programs and
CMake/ImGui/Qt, Flutter and Tauri projects. All are discovered under `app/`.

```toml
[[app]]
name = "basic"
path = "app/basic/main.cpp"
# framework = "cpp"  # Optional: inferred from a source file or main.cpp/.cc/.cxx
```

```bash
ccgo run --app basic
ccgo run --app basic --release --build-only
```

Simple C++ apps use a generated CMake project; full projects keep their own build
configuration:

```toml
[[app]]
name = "imgui-demo"
path = "app/imgui"
framework = "cmake"
target = "imgui_demo"
executable = "imgui_demo"
# build_args = ["-DCMAKE_PREFIX_PATH=/path/to/Qt"]
# run_args = ["--config", "demo.json"]

[[app]]
name = "flutter-demo"
path = "app/flutter-demo"
framework = "flutter"
# platform = "android"  # build-only defaults to the host desktop platform
# device = "device-id"  # desktop defaults to platform; mobile lets Flutter select

[[app]]
name = "tauri-demo"
path = "app/tauri-demo"
framework = "tauri"
```

```bash
ccgo run --app imgui-demo
ccgo run --app imgui-demo --release --build-only
ccgo run --app flutter-demo -- --dart-define=MODE=demo
ccgo run --app tauri-demo --release
```

`path` defaults to `app/<name>` or a flat `app/<name>.cpp`/`.cc`/`.cxx` file. If no `[[app]]` is declared, that directory
can also be discovered directly. Omit `framework` to detect a source file, `main.cpp`/`.cc`/`.cxx`, `CMakeLists.txt`,
`pubspec.yaml` or `src-tauri/tauri.conf.json` (JSON5/Tauri.toml also supported).
If several match, set `framework` explicitly.

| Framework | Default run | `--build-only` |
|-----------|-------------|----------------|
| `cpp` (single source) | Compile and execute | Compile only |
| `cmake` (ImGui/Qt/custom) | Configure, build, execute | Configure and build |
| `flutter` | `flutter run --device-id <device> --debug` | `flutter build <platform> --debug` |
| `tauri` | `cargo tauri dev` | `cargo tauri build --debug` |

`--release` switches each backend to release mode. CMake uses the app's own
sources, dependencies and resources, supports `target`, and builds under
`target/run/app/<name>/<debug|release>/`. The executable defaults to `target`
or `name` (plus `.exe` on Windows); set `executable` for another path, such as
`bin/demo` or `Demo.app`. It is resolved relative to the build/config directory.
The executable runs from the app's source directory so relative resources work.

For C++/CMake, `build_args` are configure options and `run_args` are program arguments;
arguments after `--` are appended to program arguments. For Flutter/Tauri,
`build_args` apply to build-only and `run_args` to normal run; arguments after
`--` are forwarded to the selected framework command. These are argument arrays,
not shell strings. ccgo feature flags are not supported for apps; use framework
options instead. `--app` and `--bin` are mutually exclusive.

Simple C++ apps compile one entry source and can link the project library from
`target/run/lib`; use CMake for multi-source projects. `ccgo clean app` cleans
`target/run/app/` and application build caches.

Install each toolchain and the application's dependencies first. ccgo does not
generate Flutter/Tauri/Qt projects, import/build the C++ SDK automatically, or
provide a universal mobile packaging pipeline. ImGui and Qt use their own CMake
integration; the template includes a standalone ImGui/GLFW/OpenGL desktop app.

## Publishing Configuration

### Maven Publishing (Android/KMP)

`[publish.android.maven].dependencies` is the single source of truth for
Android dependencies: both the Gradle CCGO plugin and `ccgo publish android`
read it, so `android/gradle/libs.versions.toml` no longer needs a duplicated
`commDependencies` list.

```toml
[publish.android.maven]
group_id = "com.example.mylib"
artifact_id = "mylib"  # Optional, defaults to package name
channel_desc = ""       # e.g., "beta", "release"

dependencies = [
    "com.example:dep1:1.0.0",
    "com.example:dep2:2.0.0"
]
```

### Apple Publishing (CocoaPods/SPM)

```toml
[publish.apple]
pod_name = "MyLib"
platforms = ["ios", "macos"]
min_ios_version = "13.0"
min_macos_version = "10.15"
summary = "My library description"

[publish.apple.cocoapods]
enabled = true
repo = "trunk"  # or "private" with spec_repo URL
license = "MIT"
homepage = "https://github.com/user/mylib"
static_framework = true

[publish.apple.spm]
enabled = true
git_url = "https://github.com/user/mylib"
use_local_path = false
```

### OHOS Publishing (OHPM)

`ccgo build ohos` / `ccgo publish ohos` sync the package name and dependencies
from `[publish.ohos.ohpm]` into `ohos/main_ohos_sdk/oh-package.json5`, keeping
local `file:` native-library entries. Dependencies accept `{ name, version }`
tables, `"@scope/pkg:^1.0.0"` strings, or a table map.

```toml
[publish.ohos.ohpm]
name_id = "@example/mylib"
registry = "official"  # official, private, or local
dependencies = [
    { name = "@example/stdcomm", version = "^0.0.7" },
]
```

---

## Complete Examples

### Single Package Library

```toml
[package]
name = "mylib"
version = "1.0.0"
description = "My C++ library"
authors = ["Developer <dev@example.com>"]
license = "MIT"
repository = "https://github.com/user/mylib"

[[dependencies]]
name = "fmt"
version = "^10.0"
git = "https://github.com/fmtlib/fmt.git"

[[dependencies]]
name = "spdlog"
version = "^1.12"
optional = true

[features]
default = ["std"]
std = []
logging = ["spdlog"]

[build]
parallel = true
jobs = 4
symbol_visibility = false

[platforms.android]
min_sdk = 21
architectures = ["arm64-v8a", "x86_64"]

[platforms.ios]
min_version = "13.0"
```

### Workspace with Multiple Packages

**Workspace root (CCGO.toml):**

```toml
[workspace]
members = ["core", "utils", "app/*"]
exclude = ["app/old"]
resolver = "2"

[[workspace.dependencies]]
name = "fmt"
version = "^10.0"
git = "https://github.com/fmtlib/fmt.git"
features = ["std"]

[[workspace.dependencies]]
name = "googletest"
version = "^1.14"
git = "https://github.com/google/googletest.git"

# Optional: workspace root can also be a package
[package]
name = "myproject"
version = "1.0.0"
```

**Member package (core/CCGO.toml):**

```toml
[package]
name = "myproject-core"
version = "1.0.0"
description = "Core library"

[[dependencies]]
name = "fmt"
workspace = true  # Inherit from workspace

[[dependencies]]
name = "spdlog"
version = "^1.12"
git = "https://github.com/gabime/spdlog.git"
```

**Member package (utils/CCGO.toml):**

```toml
[package]
name = "myproject-utils"
version = "1.0.0"
description = "Utility library"

[[dependencies]]
name = "fmt"
workspace = true
features = ["chrono"]  # Add extra features to workspace dependency

[[dependencies]]
name = "myproject-core"
path = "../core"  # Depend on another workspace member
```

### Library with Binaries and Examples

```toml
[package]
name = "advanced-lib"
version = "2.0.0"
description = "Advanced C++ library with CLI tools"
license = "Apache-2.0"

[[dependencies]]
name = "fmt"
version = "^10.0"

[[dependencies]]
name = "argparse"
version = "^2.9"
optional = true

[features]
default = []
cli = ["argparse"]

[[bin]]
name = "mytool"
path = "src/bin/tool.cpp"

[[bin]]
name = "converter"
path = "src/bin/converter.cpp"

[[app]]
name = "basic"
# Defaults to app/basic.cpp

[[app]]
name = "advanced"
path = "app/advanced/main.cpp"

[build]
parallel = true

[platforms.android]
min_sdk = 21
architectures = ["arm64-v8a"]

[platforms.linux]
architectures = ["x86_64", "aarch64"]
```

---

## Version Migration Notes

### From Python CLI (v3.0) to Rust CLI (v3.1+)

Key changes in CCGO.toml format:

1. **Section names:**
   - `[project]` is now `[package]` (but `[project]` still works as alias)

2. **New features:**
   - `[workspace]` section for multi-package projects
   - `[features]` section for conditional compilation
   - `[[bin]]` and `[[app]]` sections for executables
   - `workspace = true` for dependency inheritance
   - `resolver` field in workspace config

3. **Dependencies:**
   - Changed from dictionary format to array of tables (`[[dependencies]]`)
   - Added support for workspace dependency inheritance
   - Added `optional`, `features`, `default_features` fields

4. **Platform configurations:**
   - Moved to `[platforms.<name>]` sections
   - Simplified field names (e.g., `min_sdk` instead of Android-specific names)

5. **Build configuration:**
   - New `[build]` section
   - Added `parallel`, `jobs`, `submodule_deps` fields

---

## Best Practices

1. **Version Control**: Always commit `CCGO.toml` to version control
2. **Semantic Versioning**: Use proper semver (MAJOR.MINOR.PATCH)
3. **Package Names**: Use lowercase names without spaces (kebab-case recommended)
4. **Workspace Organization**:
   - Use workspaces for related packages
   - Define shared dependencies in workspace root
   - Use `resolver = "2"` for better dependency resolution
5. **Features**:
   - Keep `default` features minimal
   - Use features to make dependencies optional
   - Document features in README
6. **Platform Support**: Only configure platforms you actually support
7. **Dependencies**:
   - Pin versions in production (`tag` or `rev` for git dependencies)
   - Use `^` version ranges for flexibility in development
   - Use lockfile (`CCGO.toml.lock`) for reproducible builds

---

## Validation

CCGO validates `CCGO.toml` when parsing. Common errors:

| Error | Cause | Solution |
|-------|-------|----------|
| "must contain either [package] or [workspace]" | Missing both sections | Add at least one section |
| "Invalid version requirement" | Bad semver syntax | Fix version string (e.g., "^1.0.0") |
| "Unknown feature" | Requesting undefined feature | Check `[features]` section |
| "workspace dependency not found" | `workspace = true` but not in workspace deps | Add to `[[workspace.dependencies]]` |
| "Failed to parse CCGO.toml" | TOML syntax error | Check TOML syntax |

---

## See Also

- [CLI Reference](cli.md) - CCGO command-line interface
- [Quick Start](../getting-started/quickstart.md) - Quick start guide
- [Project Structure](../getting-started/project-structure.md) - Project organization
- [Dependency Management](../features/dependency-management.md) - Managing dependencies

## Per-directory compiler options

Use `directory_options` to append compiler options to C/C++ source files in selected directories, for example to relax warnings in vendored code. This feature requires CMake 3.19 or newer.

```toml
[[build.cmake.directory_options]]
path = "src/third_party/rapidjson"
recursive = true
cpp_flags = ["-Wno-error=unused-but-set-variable"]

[[platforms.ios.build.cmake.directory_options]]
path = "src/legacy"
recursive = false
c_flags = ["-Wno-error=deprecated-declarations"]
cpp_flags = ["-Wno-error=deprecated-declarations"]
```

- `path` names an existing directory relative to the project root containing `CCGO.toml`. Absolute paths, parent traversal (`..`), and globs are not supported.
- `recursive` defaults to `true`. With `false`, only source files directly inside the directory match.
- `c_flags` applies to C and `cpp_flags` to C++. Each array item is one compiler argument; spaces are supported, semicolons, `>` and CMake generator expressions are rejected.
- Matching rules append in declaration order. Path boundaries are respected: `src/foo` does not match `src/foobar`. Source properties apply in each target's CMake directory, including sources shared across subdirectories and upstream adapter builds.
- Merge order is global build, global profile, platform build, platform profile. Profiles accept the same array under `[profile.NAME.cmake]` and `[profile.NAME.platforms.ios.build.cmake]`; profile inheritance follows the existing `merge = "replace" / "extend"` behavior.

Prefer `-Wno-error=xxx` to retain diagnostics. `-Wno-xxx` suppresses the warning entirely. Flags are compiler-specific; use platform rules for Clang/GCC versus MSVC.

Matching uses the source file being compiled. If a business `.cpp` includes a third-party `writer.h`, configuring only the header directory does not relax warnings for that translation unit: configure the directory containing the `.cpp`. Target sources expressed through generator expressions are currently skipped.

Rules apply at the end of configure. After editing or removing rules, run `ccgo build` to configure again; no manual build-directory cleanup is needed. The feature uses `CMAKE_PROJECT_INCLUDE` and preserves other project includes explicitly supplied through CMake `-D` arguments.

## Custom link libraries, options, and Apple frameworks

Configure dependencies of the final SDK targets directly, without editing global templates or writing an injection script:

```toml
[platforms.ios.build.cmake]
link_libraries = ["resolv", "z"]
frameworks = ["Security", "SystemConfiguration"]
link_options = ["LINKER:-dead_strip"]
```

| Field | Contents | Scope |
| --- | --- | --- |
| `link_libraries` | System library names, existing CMake target names, or absolute library paths | Final SDK targets |
| `link_options` | One option per item; CMake `LINKER:`, `SHELL:`, and generator expressions are supported | Applied directly to dynamic targets; static targets pass options to consumers through their interface |
| `frameworks` | Apple framework names without the `-framework` prefix | Final Apple SDK targets; rejected on other platforms |

The fields also work under `[build.cmake]`, `[profile.NAME.cmake]`, and `[profile.NAME.platforms.ios.build.cmake]`. Merge order is global build, global profile, platform build, platform profile. Profile inheritance honors `merge = "replace" / "extend"`. Lists append in order; entries must be nonempty and cannot contain semicolons. Options must be appropriate for the selected platform and linker.

This feature requires CMake 3.19+. Settings append to target `LINK_LIBRARIES` / `LINK_OPTIONS` properties at the end of configure, independently of global variables such as `CMAKE_SHARED_LINKER_FLAGS`. Toolchain overrides of those variables cannot discard these settings, and unrelated module targets do not receive them. The feature shares the per-directory settings project hook and preserves explicitly supplied `CMAKE_PROJECT_INCLUDE` scripts.

Generated projects configure the final static/shared SDK targets. Upstream adapters configure the target named by `build.cmake.target`, including aliases. Custom root projects must expose targets named after the project or `<project>_static`, or set `STATIC_TARGET` / `SHARED_TARGET`. Configuration fails if no matching target exists.

Static targets declare these dependencies through their interface, without embedding system libraries or additional archives into the `.a`. These settings do not automatically populate CocoaPods, SPM, or other publication metadata when distributing standalone SDK ZIPs / XCFrameworks. External consumers must still declare the required dependencies. Run `ccgo build` again after editing or removing settings.

Standard `CMAKE_SHARED_LINKER_FLAGS` arguments are also supported without requiring a ccgo-specific variable from users:

```toml
[platforms.ios.build.cmake]
arguments = ["-DCMAKE_SHARED_LINKER_FLAGS:STRING=-lresolv"]
```

Before invoking the toolchain, ccgo captures the standard variable from the current configure command and passes it internally as `CCGO_CMAKE_SHARED_LINKER_FLAGS`. At the end of configure, it checks the target directory's global linker flags and the target's `LINK_FLAGS`. If the complete requested value is already retained, it adds nothing; otherwise, it appends the value to the final shared SDK target's `LINK_FLAGS`. This repairs normal-variable shadowing by the iOS/tvOS/watchOS toolchains. Both `-DNAME=value` / `-DNAME:STRING=value` and separate `"-D", "NAME=value"` forms are supported. The last definition wins, and argument quoting is preserved.

This compatibility behavior repairs only `CMAKE_SHARED_LINKER_FLAGS`; it does not apply those flags to static libraries or executables. The standard variable retains its existing global scope: toolchains that preserve it also apply it to unrelated shared targets. Use native `link_libraries` / `link_options` when settings must be limited to final SDK targets. Other arbitrary `-D` variables retain CMake/toolchain behavior.

For advanced scripting, use `cmake_file` under `[platforms.ios.build]`, alongside `cmake`, rather than inside `[platforms.ios.build.cmake]`. An explicit `cmake_file` disables root `CCGO.cmake` auto-discovery; set `cmake_file = "CCGO.cmake"` under `[build]` as well if both scripts are needed.
