# CLI Command Reference

Complete command-line reference for all CCGO commands.

## Overview

CCGO provides a comprehensive CLI for C++ cross-platform development with fast startup times and zero Python dependencies (Rust implementation).

## Global Options

Available for all commands:

```bash
ccgo [GLOBAL_OPTIONS] <COMMAND> [COMMAND_OPTIONS]
```

| Option | Description |
|--------|-------------|
| `-h, --help` | Print help information |
| `-V, --version` | Print version information |
| `-v, --verbose` | Enable verbose output |
| `--no-color` | Disable colored terminal output |

## Commands Overview

| Category | Command | Description |
|----------|---------|-------------|
| **Project** | [new](#new) | Create a new project |
| | [init](#init) | Initialize CCGO in existing project |
| **Build** | [build](#build) | Build for target platform |
| | [run](#run) | Build and run example/binary |
| | [test](#test) | Run GoogleTest unit tests |
| | [bench](#bench) | Run Google Benchmark benchmarks |
| | [doc](#doc) | Generate Doxygen documentation |
| **Dependencies** | [install](#install) | Install dependencies from CCGO.toml |
| | [add](#add) | Add a dependency |
| | [remove](#remove) | Remove a dependency |
| | [update](#update) | Update dependencies to latest versions |
| | [vendor](#vendor) | Vendor dependencies for offline builds |
| | [tree](#tree) | Display dependency tree |
| **Discovery** | [search](#search) | Search for packages |
| | [collection](#collection) | Manage package collections |
| **Publishing** | [publish](#publish) | Publish to package managers |
| | [package](#package) | Package SDK for distribution |
| **Maintenance** | [check](#check) | Check platform requirements |
| | [clean](#clean) | Clean build artifacts |
| | [tag](#tag) | Create version tag |

---

## new

Create a new CCGO project from template.

```bash
ccgo new [OPTIONS] <NAME>
```

### Arguments

- `<NAME>` - Project name (required)

### Options

| Option | Description |
|--------|-------------|
| `--template <URL>` | Custom Copier template URL |
| `--defaults` | Use default values without prompting |
| `--vcs-ref <REF>` | Template git reference (branch/tag) |

### Examples

```bash
# Create new project with interactive prompts
ccgo new myproject

# Create with defaults
ccgo new myproject --defaults

# Use custom template
ccgo new myproject --template https://github.com/user/template

# Use specific template version
ccgo new myproject --vcs-ref v2.0.0
```

---

## init

Initialize CCGO in an existing project.

```bash
ccgo init [OPTIONS]
```

### Options

| Option | Description |
|--------|-------------|
| `--template <URL>` | Custom Copier template URL |
| `--defaults` | Use default values without prompting |
| `--force` | Overwrite existing files |

### Examples

```bash
# Initialize in current directory
ccgo init

# Force overwrite existing files
ccgo init --force
```

---

## build

Build C++ library for specific platform(s).

```bash
ccgo build [OPTIONS] <TARGET>
```

### Arguments

- `<TARGET>` - Build target (required)

**Available Targets:**

| Target | Description |
|--------|-------------|
| `all` | All supported platforms |
| `apple` | All Apple platforms (iOS, macOS, watchOS, tvOS) |
| `android` | Android (NDK-based) |
| `ios` | iOS (arm64, simulator) |
| `macos` | macOS (x86_64, arm64 universal) |
| `windows` | Windows (MSVC/MinGW) |
| `linux` | Linux (GCC/Clang) |
| `ohos` | OpenHarmony (Hvigor-based) |
| `watchos` | Apple Watch |
| `tvos` | Apple TV |
| `kmp` | Kotlin Multiplatform |
| `conan` | Conan package |

### Options

| Option | Description |
|--------|-------------|
| `--arch <ARCH>` | Target architectures (comma-separated) |
| `--build-as <TYPE>` | `static`, `shared`, or `all` (default: `all`) |
| `--docker` | Build using Docker container |
| `--auto-docker` | Auto-detect and use Docker when native build not possible |
| `-j, --jobs <N>` | Parallel build jobs; Android ABI workers share this budget |
| `--abi-jobs <N>` | Maximum concurrent Android ABIs; default `1` |
| `--cache <TOOL>` | `auto` (default), `ccache`, `sccache`, or `none` |
| `--ide-project` | Generate IDE project files (Xcode, Visual Studio, etc.) |
| `--release` | Build in release mode (default: debug) |
| `--native-only` | Build native libraries only, skip AAR/HAR packaging |
| `--toolchain <TOOL>` | Windows toolchain: `msvc`, `mingw`, `all` (default: `all`) |
| `--dev` | Development mode (use pre-built ccgo from GitHub in Docker) |
| `-F, --features <FEATURES>` | Enable features (comma-separated) |
| `--no-default-features` | Disable default features |
| `--all-features` | Enable all available features |

### Android ABI Parallelism And Compiler Caching

```bash
# Total budget: 12 compile jobs, at most 2 ABIs at once (-j6 per ABI)
ccgo build android --arch arm64-v8a,armeabi-v7a,x86_64 --release \
  --abi-jobs 2 -j 12 --cache ccache --analytics
```

`--abi-jobs` defaults to `1` and controls only Android ABI concurrency. Worker count is bounded by the requested count, ABI count, and total `--jobs` budget. Each worker gets `floor(jobs / workers)` compile jobs, rather than the full `-j` budget per ABI. Configure runs serially to protect generated files shared in the source tree; compilation runs concurrently. Static/shared rounds, archiving, and Gradle packaging retain their phase ordering. All workers finish before reporting a failure or starting packaging. Duplicate ABIs, including aliases for the same ABI, build only once.

The compile job budget is capped at the logical CPUs available to the current process, even for explicit `-j` values. CPU detection uses the operating system availability API (including supported Linux affinity and cgroup limits); if detection fails, the budget is one job. ccgo prints the requested and effective budget. This cap applies per ccgo process; separate CI jobs still share the machine.

At build startup, ccgo prints a best-effort resource snapshot: OS/architecture, CPU model, available logical processors, reported frequency, memory, swap/pagefile, and free/total disk space for the project and build directory. Linux additionally reports host-visible load and readable cgroup v1/v2 CPU, memory and swap limits, usage, and cumulative throttling counters. Frequency availability depends on the hardware/OS; missing fields are shown as `unavailable`. These are point-in-time diagnostics, not peak usage or a benchmark. System queries have a timeout and never prevent the build. Docker builds label this snapshot as the ccgo caller host; it does not describe the build container.

Performance data is also structured JSON. SDK `meta/<platform>/build_info.json` and the full build-info log include an optional `performance` object; `--analytics` stores the same snapshot in history. It contains `machine`, requested/effective job budgets, numeric stage durations, and the slowest five stages. Archive-time snapshots have `finalized: false`. When the command returns (including errors after report initialization), ccgo writes a final report with `finalized: true`, `success`, and elapsed wall time to `<build_dir>/meta/build-performance-<timestamp>-<pid>.json` and prints its path. Unique filenames keep concurrent builds separate. Existing metadata without `performance` remains readable. Machine snapshots include numeric available CPU count and disk byte counts, plus resource details with names, values and units.

Build timing is printed without `--analytics`: each Android ABI/linkage reports native elapsed time, with CMake configure/build/install timings, the native phase wall time, Gradle assemble time (when run), and command total time including dependency fetching. A Top 5 ranks measured stages, excluding enclosing native totals to avoid duplicate rankings. Parallel timings overlap and must not be summed. Interrupted stages report elapsed time too; these measurements are stage timings, not individual source-file compiler timings.

Compiler caching is already integrated. Default `--cache auto` prefers sccache, then ccache, and continues without caching when neither is available. Explicit `--cache ccache` / `--cache sccache` fails if the tool is missing or cannot run. `--cache none` clears compiler launchers retained in CMakeCache from a previous configure. Docker forwards the options and detects cache tools inside the container.

Different ABIs cannot reuse the same object files. Cache benefits primarily come from subsequent builds with the same ABI and compatible compiler inputs. Static/shared hits also depend on macros, PIC, include paths, and debug paths. Inspect actual cache statistics:

```bash
ccache --zero-stats
# Run the build
ccache --show-stats
```

Compare `--abi-jobs 1 -j 12`, `--abi-jobs 2 -j 12`, and `--abi-jobs 3 -j 12` using identical sources, NDK, build-directory state, and cache warmth, and monitor peak memory. ABI concurrency does not guarantee a speedup if a single ABI already saturates the CPU; it does not reduce the translation units required for a cold build.

### Platform-Specific Architectures

**Android:**
- `armeabi-v7a` - ARM 32-bit
- `arm64-v8a` - ARM 64-bit (default)
- `x86` - Intel 32-bit (emulator)
- `x86_64` - Intel 64-bit (emulator)

**iOS:**
- `arm64` - iPhone/iPad (default)
- `simulator` - Simulator (auto-detects host arch)

**macOS:**
- `x86_64` - Intel Macs
- `arm64` - Apple Silicon
- Universal binary created by default (both architectures)

**Windows:**
- `x86_64` - 64-bit (default)

**Linux:**
- `x86_64` - 64-bit (default)
- `aarch64` - ARM 64-bit

**OpenHarmony:**
- `armeabi-v7a` - ARM 32-bit
- `arm64-v8a` - ARM 64-bit (default)
- `x86_64` - Intel 64-bit

### Features System

Control conditional compilation with features:

```bash
# Enable specific features
ccgo build android --features networking,ssl

# Disable default features and enable only specific ones
ccgo build android --features minimal --no-default-features

# Enable all features
ccgo build android --all-features
```

Features are defined in `CCGO.toml`:

```toml
[features]
default = ["networking"]
networking = []
ssl = ["networking"]
advanced = ["networking", "ssl"]
```

### Docker Builds

Build any platform from any OS using Docker:

```bash
# Explicit Docker usage
ccgo build linux --docker
ccgo build windows --docker
ccgo build android --docker

# Auto-detect when needed (e.g., building Linux from macOS)
ccgo build linux --auto-docker
```

**Benefits:**
- Universal cross-compilation
- No local toolchain installation required
- Consistent build environment
- Pre-built images from Docker Hub

### Examples

```bash
# Build Android with specific architectures
ccgo build android --arch arm64-v8a,armeabi-v7a

# Build iOS in release mode
ccgo build ios --release

# Build for all Apple platforms
ccgo build apple --release

# Build Windows with MSVC toolchain only
ccgo build windows --toolchain msvc

# Build Linux using Docker (from macOS/Windows)
ccgo build linux --docker

# Build with parallel jobs
ccgo build android -j 8

# Build and generate Xcode project
ccgo build ios --ide-project

# Build with specific features
ccgo build android --features networking,ssl --release

# Build all platforms
ccgo build all --release
```

### Build Output

Builds are output to `target/<platform>/` with unified archive structure:

```
target/android/
└── mylib_Android_SDK-1.0.0.zip
    ├── lib/
    │   ├── static/arm64-v8a/libmylib.a
    │   └── shared/arm64-v8a/libmylib.so
    ├── haars/mylib.aar
    ├── include/mylib/
    └── build_info.json
```

---

## test

Run project tests.

```bash
ccgo test [OPTIONS]
```

### Options

| Option | Description |
|--------|-------------|
| `--filter <PATTERN>` | Run tests matching pattern |
| `--verbose` | Verbose test output |
| `--build-only` | Build tests without running them |
| `--run-only` | Run existing tests without building or auto-fetching |
| `--list` | List existing tests without building or auto-fetching |
| `--no-fetch` | Skip automatic fetching of missing project dependencies |
| `--ide-project` | Fetch required dependencies and generate a test IDE project |

Before building tests, ccgo checks dependencies declared in `CCGO.toml` and uses the same automatic fetch as `ccgo build` for missing dependencies. Fetch failures stop execution before CMake configure. This also applies to `--build-only` and `--ide-project`; installed dependencies do not trigger another fetch through this check. Use `--no-fetch` in offline or pre-provisioned CI environments. This handles declared project dependencies; fetching GoogleTest itself remains the responsibility of the project's CMake configuration.

Generated GoogleTest targets reuse dependency discovery to link prebuilt SDKs from `vendor/`, `.ccgo/deps/`, and `third_party/`, rather than relying only on the legacy `third_party/` binary scan. The default preference is static, with shared fallback when static libraries are absent. On Unix, runtime search paths are retained so tests installed under `out/` can load shared dependencies. Existing built-in templates in `~/.ccgo/cmake` receive precise migrations of this link logic, preserving other local edits without a manual cache reset.

The default macOS test deployment target now matches native macOS builds (`10.15`), replacing the hard-coded `10.9`. Override it explicitly when needed:

```toml
[platforms.macos]
min_version = "12.0"
```

### Examples

```bash
# Run all tests
ccgo test

# Run specific test
ccgo test --filter test_name

# Run tests verbosely
ccgo test --verbose
```

---

## bench

Run project benchmarks.

```bash
ccgo bench [OPTIONS] [PLATFORM]
```

### Arguments

- `[PLATFORM]` - Platform to benchmark on (default: current)

### Options

| Option | Description |
|--------|-------------|
| `--filter <PATTERN>` | Run benchmarks matching pattern |
| `--baseline <NAME>` | Save/compare against baseline |
| `--no-fetch` | Skip automatic fetching of missing project dependencies |

Before building benchmarks, ccgo checks dependencies declared in `CCGO.toml` and uses the same automatic fetch as `ccgo build` for missing dependencies (variant-aware, so `--variant` fetches into the overlay's dependency root). Fetch failures stop execution before CMake configure. This is skipped for `--no-fetch`, saved-run listing (`--list-runs`), and `--run-only` without `--ide-project`.

### Examples

```bash
# Run all benchmarks
ccgo bench

# Run specific benchmark
ccgo bench --filter bench_name

# Save baseline
ccgo bench --baseline main

# Compare against baseline
ccgo bench --baseline main
```

---

## doc

Generate project documentation.

```bash
ccgo doc [OPTIONS]
```

### Options

| Option | Description |
|--------|-------------|
| `--open` | Open documentation in browser |
| `--no-deps` | Don't include dependencies |
| `--format <FMT>` | Output format: html, markdown |

### Examples

```bash
# Generate and open documentation
ccgo doc --open

# Generate markdown docs
ccgo doc --format markdown
```

---

## install

Install project dependencies.

```bash
ccgo install [OPTIONS]
```

### Options

| Option | Description |
|--------|-------------|
| `--locked` | Use exact versions from CCGO.lock |
| `--offline` | Use vendored dependencies only |

### Examples

```bash
# Install dependencies
ccgo install

# Install with locked versions
ccgo install --locked

# Offline install
ccgo install --offline
```

---

## Concurrent Fetch And Windows CI

Different projects can share `CCGO_HOME`. A project-level process lock protects dependency installation, `CCGO.lock` updates, and pending markers within one project. Markers live under `<project>/.ccgo/pending-installs/`. When a cached package itself is used as a source project, the location can be `CCGO_HOME/packages/<name>/<version>/.ccgo/pending-installs/`.

Markers use exclusive creation: an existing marker is left untouched, avoiding Windows sharing conflicts caused by replacing the same file. An empty marker left by process termination still signals that validation is required, until installation and lockfile persistence finish. This does not replace project locking or permit concurrent overwrites of a package directory.

For stronger CI isolation, give each job a separate workspace and `CCGO_HOME`, for example within one PowerShell step:

```powershell
$env:CCGO_HOME = Join-Path $env:TEMP ("ccgo-" + [guid]::NewGuid().ToString("N"))
ccgo fetch
ccgo build windows --no-fetch
```

If dependencies exist only in the local packages cache populated by `ccgo install`, restore those packages into the isolated cache first, or use registry/git sources. Alternatively, fetch in a preparation stage and use `build --no-fetch` / `test --no-fetch` in prepared independent workspaces. Avoid forced reinstalls or manual cleanup of package directories used by active jobs; do not delete pending markers to hide failed installations. For Windows failures, retain the ccgo version, complete path, and OS error code to distinguish locking, permissions, and external file handles.

## update

Update dependencies to latest compatible versions.

```bash
ccgo update [OPTIONS] [DEPENDENCY]
```

### Arguments

- `[DEPENDENCY]` - Specific dependency to update (optional)

### Options

| Option | Description |
|--------|-------------|
| `--dry-run` | Show what would be updated |

### Examples

```bash
# Update all dependencies
ccgo update

# Update specific dependency
ccgo update spdlog

# Dry run
ccgo update --dry-run
```

---

## vendor

Copy all dependencies to vendor/ directory for offline builds.

```bash
ccgo vendor [OPTIONS]
```

### Options

| Option | Description |
|--------|-------------|
| `--no-delete` | Don't delete existing vendor directory |

### Examples

```bash
# Vendor all dependencies
ccgo vendor

# Preserve existing vendor directory
ccgo vendor --no-delete
```

---

## tree

Display project dependency tree with various visualization options.

```bash
ccgo tree [OPTIONS] [PACKAGE]
```

### Arguments

- `[PACKAGE]` - Show dependencies of a specific package (optional)

### Options

| Option | Description |
|--------|-------------|
| `-d, --depth <DEPTH>` | Maximum depth to display (default: unlimited) |
| `--no-dedupe` | Don't deduplicate repeated dependencies |
| `-l, --locked` | Show dependency versions from lock file |
| `-f, --format <FORMAT>` | Output format: text, json, dot (default: text) |
| `--duplicates` | Show only duplicate dependencies |
| `-i, --invert <PACKAGE>` | Show packages that depend on this package |
| `--conflicts` | Highlight version conflicts |

### Output Formats

**Text** (default):
- Tree-style visualization with box-drawing characters
- Shows dependency hierarchy
- Marks duplicates with `(*)`

**JSON**:
- Structured data with version and source information
- Includes conflict detection results
- Suitable for programmatic processing

**DOT** (Graphviz):
- Graph visualization format
- Highlights conflicts in red
- Can be rendered with `dot` command

### Examples

```bash
# Show full dependency tree
ccgo tree

# Limit depth to 2 levels
ccgo tree --depth 2

# Show specific package dependencies
ccgo tree spdlog

# Show all occurrences (no deduplication)
ccgo tree --no-dedupe

# Output as JSON
ccgo tree --format json

# Generate Graphviz diagram
ccgo tree --format dot > deps.dot
dot -Tpng deps.dot -o deps.png

# Show reverse dependencies
ccgo tree --invert fmt

# Highlight version conflicts
ccgo tree --conflicts

# Show only duplicate dependencies
ccgo tree --duplicates

# Use locked versions from CCGO.toml.lock
ccgo tree --locked
```

---

## search

Search for packages in subscribed collections.

```bash
ccgo search <QUERY> [OPTIONS]
```

### Arguments

- `<QUERY>` - Search keyword or pattern (required)

### Options

| Option | Description |
|--------|-------------|
| `-c, --collection <NAME>` | Search only in specific collection |
| `-d, --details` | Show detailed package information |
| `--limit <N>` | Limit number of results (default: 20) |

### Examples

```bash
# Search all collections for packages
ccgo search json

# Search in specific collection
ccgo search logging --collection official

# Show detailed information
ccgo search crypto --details

# Limit results to 50
ccgo search lib --limit 50

# Combined options
ccgo search network --collection community --details --limit 10
```

### Search Results

Results include:
- Package name and version
- Summary description
- Source collection
- Repository URL (with --details)
- Supported platforms (with --details)
- License information (with --details)
- Keywords (with --details)

---

## collection

Manage package collections for discovery.

```bash
ccgo collection <SUBCOMMAND> [OPTIONS]
```

### Subcommands

| Subcommand | Description |
|------------|-------------|
| `add <URL>` | Add a new collection |
| `list` | List all subscribed collections |
| `remove <NAME>` | Remove a collection |
| `refresh [NAME]` | Refresh collection(s) |

### collection add

Add a new package collection.

```bash
ccgo collection add <URL>
```

**Supported URL schemes:**
- `file://` - Local file path
- `http://` - HTTP URL
- `https://` - HTTPS URL

**Arguments:**
- `<URL>` - Collection URL (required)

**Examples:**
```bash
# Add official collection
ccgo collection add https://ccgo.dev/collections/official.json

# Add community collection
ccgo collection add https://ccgo.dev/collections/community.json

# Add local collection
ccgo collection add file:///path/to/my-collection.json

# Add from HTTP
ccgo collection add http://example.com/packages.json
```

### collection list

List all subscribed collections.

```bash
ccgo collection list [OPTIONS]
```

**Options:**

| Option | Description |
|--------|-------------|
| `-d, --details` | Show detailed information |

**Examples:**
```bash
# List collections
ccgo collection list

# Show detailed information
ccgo collection list --details
```

### collection remove

Remove a subscribed collection.

```bash
ccgo collection remove <NAME_OR_URL>
```

**Arguments:**
- `<NAME_OR_URL>` - Collection name or URL (required)

**Examples:**
```bash
# Remove by name
ccgo collection remove official

# Remove by URL
ccgo collection remove https://ccgo.dev/collections/community.json
```

### collection refresh

Refresh collection data.

```bash
ccgo collection refresh [NAME]
```

**Arguments:**
- `[NAME]` - Collection name to refresh (optional, default: all)

**Examples:**
```bash
# Refresh all collections
ccgo collection refresh

# Refresh specific collection
ccgo collection refresh official
```

---

## add

Add a dependency to CCGO.toml.

```bash
ccgo add [OPTIONS] <DEPENDENCY>
```

### Arguments

- `<DEPENDENCY>` - Dependency specification

### Dependency Formats

```bash
# Git repository
ccgo add spdlog --git https://github.com/gabime/spdlog.git --tag v1.12.0

# Local path
ccgo add mylib --path ../mylib

# Registry (future)
ccgo add fmt@10.1.1
```

### Options

| Option | Description |
|--------|-------------|
| `--git <URL>` | Git repository URL |
| `--tag <TAG>` | Git tag |
| `--branch <BRANCH>` | Git branch |
| `--rev <REV>` | Git revision |
| `--path <PATH>` | Local path |

### Examples

```bash
# Add from Git with tag
ccgo add spdlog --git https://github.com/gabime/spdlog.git --tag v1.12.0

# Add from local path
ccgo add mylib --path ../mylib
```

---

## remove

Remove a dependency from CCGO.toml.

```bash
ccgo remove <DEPENDENCY>
```

### Arguments

- `<DEPENDENCY>` - Dependency name

### Examples

```bash
# Remove dependency
ccgo remove spdlog
```

---

## publish

Publish library to registry.

```bash
ccgo publish [OPTIONS] <PLATFORM>
```

### Arguments

- `<PLATFORM>` - Platform to publish: android, apple, ohos, conan, kmp, windows, vcpkg, package, doc

### Options

| Option | Description |
|--------|-------------|
| `--registry <TYPE>` | Registry: local, official, private |
| `--url <URL>` | Custom registry URL (private only) |
| `--skip-build` | Use existing build artifacts |
| `--path <PATH>` | Publish input; repeat for iOS/macOS SDK ZIPs with Apple CocoaPods and an artifact provider to generate a pod supporting both platforms |
| `--manager <MGR>` | Package manager: apple (cocoapods, spm, all) or windows (nuget) |
| `--linkage <TYPE>` | Apple artifact linkage: all (default), static, or shared (shared artifact gets a `-shared` suffix) |
| `--pod-name <NAME>` | Static CocoaPods pod name (default: podspec name) |
| `--shared-pod-name <NAME>` | Dynamic CocoaPods pod name (default: `<pod-name>Shared`) |
| `--push` | Push git tags (SPM only) |
| `--remote-name <NAME>` | Git remote name (default: origin) |

### Examples

```bash
# Publish Android to Maven Local
ccgo publish android --registry local

# Publish to Maven Central
ccgo publish android --registry official

# Publish iOS to CocoaPods
ccgo publish apple --manager cocoapods

# Publish to SPM with git push
ccgo publish apple --manager spm --push

# Publish the shared Apple XCFramework (artifact name gets -shared)
ccgo publish apple --manager spm --linkage shared --push

# Publish to private Maven
ccgo publish android --registry private --url https://maven.example.com
```

---

## check

Check if platform requirements are met.

```bash
ccgo check [OPTIONS] [PLATFORM]
```

### Arguments

- `[PLATFORM]` - Platform to check (default: all)

### Options

| Option | Description |
|--------|-------------|
| `--verbose` | Show detailed check results |
| `--no-fetch` | Skip automatic fetching of missing project dependencies |

Before checking, ccgo fetches dependencies declared in `CCGO.toml` that are missing (variant-aware, so `--variant` fetches into the overlay's dependency root), matching `ccgo build`/`ccgo test`. Fetch failures stop execution before CMake configure. Use `--no-fetch` in offline or pre-provisioned CI environments.

### Examples

```bash
# Check all platforms
ccgo check

# Check specific platform
ccgo check android --verbose
```

---

## clean

Clean build artifacts.

```bash
ccgo clean [OPTIONS]
```

### Options

| Option | Description |
|--------|-------------|
| `--dry-run` | Show what would be deleted |
| `-y, --yes` | Skip confirmation prompt |

### Examples

```bash
# Preview what will be deleted
ccgo clean --dry-run

# Clean without confirmation
ccgo clean -y
```

---

## tag

Create a version tag from CCGO.toml.

```bash
ccgo tag [OPTIONS] [VERSION]
```

### Arguments

- `[VERSION]` - Version tag (default: from CCGO.toml)

### Options

| Option | Description |
|--------|-------------|
| `-m, --message <MSG>` | Tag message |
| `--push` | Push tag to remote |

### Examples

```bash
# Create tag from CCGO.toml version
ccgo tag

# Create custom version tag
ccgo tag v2.0.0 -m "Release 2.0.0"

# Create and push tag
ccgo tag --push
```

---

## package

Package source for distribution.

```bash
ccgo package [OPTIONS]
```

### Options

| Option | Description |
|--------|-------------|
| `--format <FMT>` | Package format: tar.gz, zip (default: tar.gz) |
| `--output <PATH>` | Output path |

### Examples

```bash
# Create source package
ccgo package

# Create ZIP package
ccgo package --format zip

# Custom output path
ccgo package --output /path/to/output
```

---

## run

Build and run example or binary.

```bash
ccgo run [OPTIONS] [--app <NAME> | --bin <NAME>] [-- <ARGS>...]
```

Without an explicit target, ccgo selects the first configured app, then
an app discovered in `app/`, then the first configured binary.

### Options

| Option | Description |
|--------|-------------|
| `--bin <NAME>` | Build and run a configured binary |
| `--app <NAME>` | Build/run a C++/CMake (ImGui/Qt), Flutter or Tauri application |
| `--build-only` | Compile without running |
| `--release` | Build in release mode |
| `-- <ARGS>` | Arguments to pass to the program |

### Examples

```bash
# Run example
ccgo run --app basic

# Run with arguments
ccgo run --app basic -- --arg1 value1

# Run in release mode
ccgo run --app basic --release

# Build an application without launching its GUI
ccgo run --app imgui-demo --release --build-only
```

---

## Environment Variables

CCGO respects the following environment variables:

| Variable | Description |
|----------|-------------|
| `CCGO_HOME` | CCGO home directory (default: ~/.ccgo) |
| `ANDROID_HOME` | Android SDK path |
| `ANDROID_NDK` | Android NDK path |
| `OHOS_SDK_HOME` | OpenHarmony SDK path |
| `CCGO_CMAKE_DIR` | Custom CMake scripts directory |
| `NO_COLOR` | Disable colored output |

---

## Exit Codes

| Code | Meaning |
|------|---------|
| 0 | Success |
| 1 | General error |
| 2 | Configuration error |
| 3 | Build error |
| 4 | Dependency error |
| 101 | User cancelled operation |

---

## Getting Help

```bash
# Get help for any command
ccgo <command> --help

# Examples
ccgo build --help
ccgo publish --help
```

For more information, see:
- [CCGO.toml Reference](ccgo-toml.md)
- [Build System](../features/build-system.md)
- [Dependency Management](../features/dependency-management.md)
