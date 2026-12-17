//! Build command implementation

use std::path::Path;

use anyhow::{bail, Result};
use clap::{Args, ValueEnum};

use crate::builder::analytics::{
    count_files, get_artifact_size, get_cache_stats, BuildAnalytics, CacheStats, FileStats,
};
use crate::builder::archive::{create_build_info_full, print_build_info_json};
use crate::builder::platforms::{build_all, build_apple, get_builder};
use crate::builder::{BuildContext, BuildOptions, BuildResult};
use crate::config::CcgoConfig;
use crate::workspace::{find_workspace_root, Workspace};

fn parse_native_sdk(value: &str) -> std::result::Result<(String, std::path::PathBuf), String> {
    let (platform, path) = value.split_once('=').ok_or("Expected PLATFORM=ZIP_PATH")?;
    let platform = platform.to_ascii_lowercase();
    if !["android", "ios", "macos", "linux", "windows"].contains(&platform.as_str()) {
        return Err(format!("Unsupported native SDK platform: {platform}"));
    }
    if path.is_empty() {
        return Err("Native SDK ZIP path must not be empty".to_string());
    }
    Ok((platform, std::path::PathBuf::from(path)))
}

/// Target platform for building
#[derive(Debug, Clone, PartialEq, Eq, Hash, ValueEnum)]
pub enum BuildTarget {
    /// Build for all platforms
    All,
    /// Build for all Apple platforms
    Apple,
    /// Android platform
    Android,
    /// iOS platform
    Ios,
    /// macOS platform
    Macos,
    /// Windows platform
    Windows,
    /// Linux platform
    Linux,
    /// OpenHarmony platform
    Ohos,
    /// OpenWrt platform (musl libc, embedded Linux routers)
    Openwrt,
    /// tvOS platform
    Tvos,
    /// watchOS platform
    Watchos,
    /// Kotlin Multiplatform
    Kmp,
    /// Conan package
    Conan,
}

impl std::fmt::Display for BuildTarget {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            BuildTarget::All => write!(f, "all"),
            BuildTarget::Apple => write!(f, "apple"),
            BuildTarget::Android => write!(f, "Android"), // Capital A to match Python pyccgo
            BuildTarget::Ios => write!(f, "ios"),
            BuildTarget::Macos => write!(f, "macos"),
            BuildTarget::Windows => write!(f, "windows"),
            BuildTarget::Linux => write!(f, "linux"),
            BuildTarget::Ohos => write!(f, "ohos"),
            BuildTarget::Openwrt => write!(f, "openwrt"),
            BuildTarget::Tvos => write!(f, "tvos"),
            BuildTarget::Watchos => write!(f, "watchos"),
            BuildTarget::Kmp => write!(f, "kmp"),
            BuildTarget::Conan => write!(f, "conan"),
        }
    }
}

/// Parse the full value of the `--arch` flag into a concrete architecture list.
///
/// * Splits on commas, trims whitespace, lowercases.
/// * Expands shorthand aliases via [`normalize_arch_alias`].
/// * When any token resolves to `all`, returns an empty `Vec` — which signals
///   downstream platform builders to use their `default_architectures()`, i.e.
///   "every arch this platform builds by default". This matches what a user
///   expects from `--arch all` without duplicating the default list here.
pub fn parse_arch_arg(raw: &str, target: &BuildTarget) -> Vec<String> {
    let tokens: Vec<String> = raw
        .split(',')
        .map(|a| normalize_arch_alias(a, target))
        .filter(|a| !a.is_empty())
        .collect();

    if tokens.iter().any(|t| t == "all") {
        Vec::new()
    } else {
        tokens
    }
}

/// Normalize a user-supplied `--arch` token into the canonical name that
/// the target platform's toolchain understands.
///
/// Accepts shorthand aliases (case-insensitive) that map differently per
/// platform — `v8` means `arm64-v8a` on Android/OHOS but `arm64` on
/// macOS/iOS. Unrecognized strings pass through unchanged so the
/// platform's own validator produces the final error message.
/// Android and OHOS share the NDK ABI names.
fn normalize_ndk_abi(lower: String) -> String {
    match lower.as_str() {
        "v8" | "a64" | "arm64" | "armv8" | "aarch64" => "arm64-v8a".to_string(),
        "v7" | "a32" | "arm32" | "armv7" | "aarch32" => "armeabi-v7a".to_string(),
        "x64" => "x86_64".to_string(),
        _ => lower,
    }
}

/// Apple platforms all use the plain `arm64` / `x86_64` spelling.
fn normalize_apple_arch(lower: String) -> String {
    match lower.as_str() {
        "v8" | "a64" | "armv8" | "aarch64" => "arm64".to_string(),
        "x64" => "x86_64".to_string(),
        _ => lower,
    }
}

pub fn normalize_arch_alias(raw: &str, target: &BuildTarget) -> String {
    let lower = raw.trim().to_lowercase();
    match target {
        BuildTarget::Android | BuildTarget::Ohos => normalize_ndk_abi(lower),
        BuildTarget::Macos | BuildTarget::Ios | BuildTarget::Tvos | BuildTarget::Watchos => {
            normalize_apple_arch(lower)
        }
        BuildTarget::Linux | BuildTarget::Windows => match lower.as_str() {
            "x64" => "x86_64".to_string(),
            "arm64" | "aarch64" | "a64" | "armv8" => "aarch64".to_string(),
            _ => lower,
        },
        BuildTarget::Openwrt => match lower.as_str() {
            "mipsel" => "mipsel_24kc".to_string(),
            "mips" => "mips_24kc".to_string(),
            "arm" | "arm_cortex-a7" => "arm_cortex_a7".to_string(),
            "arm64" | "aarch64" | "a64" => "aarch64".to_string(),
            _ => lower,
        },
        // Meta-targets (All/Apple/Kmp/Conan) delegate to individual platforms
        // during dispatch; pass the token through and let the per-platform
        // step re-normalize against its concrete target.
        BuildTarget::All | BuildTarget::Apple | BuildTarget::Kmp | BuildTarget::Conan => lower,
    }
}

/// Parse the repeated `--linkage` flag into a default + per-dep override map.
///
/// Each spec entry is one of:
///   * `"<value>"`              — sets the project-wide default linkage.
///   * `"<name>=<value>"`       — sets a single dep's linkage.
///   * `"<a>,<b>,..."`          — comma-separated list of either form.
///
/// `<value>` is parsed via [`crate::config::Linkage::try_from`], so invalid
/// values (including the disallowed `"shared-embedded"`) come back with the
/// same friendly errors the TOML parser uses.
///
/// Returns `(default, per_dep_overrides)`. Later occurrences overwrite
/// earlier ones — `--linkage stdcomm=A --linkage stdcomm=B` resolves to `B`.
pub fn parse_linkage_arg(
    specs: &[String],
) -> anyhow::Result<(
    Option<crate::config::Linkage>,
    std::collections::HashMap<String, crate::config::Linkage>,
)> {
    use crate::config::Linkage;

    let mut default: Option<Linkage> = None;
    let mut per_dep: std::collections::HashMap<String, Linkage> = std::collections::HashMap::new();

    for spec in specs {
        for token in spec.split(',') {
            let token = token.trim();
            if token.is_empty() {
                continue;
            }
            match token.split_once('=') {
                Some((name, value)) => {
                    let name = name.trim();
                    if name.is_empty() {
                        anyhow::bail!(
                            "--linkage '{token}' has empty dependency name; \
                             expected '<name>=<value>' or '<value>'."
                        );
                    }
                    let parsed = Linkage::try_from(value.trim().to_string())
                        .map_err(|e| anyhow::anyhow!("--linkage {name}={value}: {e}"))?;
                    per_dep.insert(name.to_string(), parsed); // last wins
                }
                None => {
                    let parsed = Linkage::try_from(token.to_string())
                        .map_err(|e| anyhow::anyhow!("--linkage {token}: {e}"))?;
                    default = Some(parsed); // last wins
                }
            }
        }
    }

    Ok((default, per_dep))
}

/// C++ runtime to link against.
#[derive(Debug, Clone, PartialEq, Eq, Default, clap::ValueEnum)]
pub enum StlKind {
    /// Link the shared C++ runtime; libc++_shared.so must be shipped alongside
    #[default]
    #[value(name = "c++_shared")]
    CxxShared,
    /// Embed the C++ runtime into the library (publishes as the -stdembed flavor)
    #[value(name = "c++_static")]
    CxxStatic,
}

impl StlKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            StlKind::CxxShared => "c++_shared",
            StlKind::CxxStatic => "c++_static",
        }
    }
}

/// Library linking type
#[derive(Debug, Clone, Default, ValueEnum, PartialEq, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LinkType {
    /// Static library only
    Static,
    /// Shared/dynamic library only
    Shared,
    /// Both static and shared (default)
    #[default]
    #[value(alias = "both")]
    #[serde(alias = "both")]
    All,
}

impl std::fmt::Display for LinkType {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            LinkType::Static => write!(f, "static"),
            LinkType::Shared => write!(f, "shared"),
            LinkType::All => write!(f, "all"),
        }
    }
}

/// Windows toolchain selection
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, ValueEnum)]
pub enum WindowsToolchain {
    /// MSVC toolchain
    Msvc,
    /// MinGW toolchain
    Mingw,
    /// Build every available toolchain (default)
    #[default]
    All,
}

impl std::fmt::Display for WindowsToolchain {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            WindowsToolchain::Msvc => write!(f, "msvc"),
            WindowsToolchain::Mingw => write!(f, "mingw"),
            WindowsToolchain::All => write!(f, "all"),
        }
    }
}

/// Build library for specific platform
#[derive(Args, Debug)]
pub struct BuildCommand {
    /// Target platform to build
    #[arg(value_enum)]
    pub target: BuildTarget,

    /// Architectures to build (comma-separated)
    ///
    /// Canonical values per platform:
    ///   * Android  arm64-v8a, armeabi-v7a, x86_64
    ///   * OHOS     arm64-v8a, armeabi-v7a, x86_64
    ///   * macOS    arm64, x86_64   (both by default — universal)
    ///   * iOS      arm64, x86_64   (device + sim built automatically; flag is a no-op)
    ///   * Linux    x86_64, aarch64 (cross via aarch64-linux-gnu-gcc)
    ///   * Windows  x86_64, aarch64 (MSVC: ARM64 generator; MinGW: aarch64-w64-mingw32-gcc)
    ///
    /// Accepted aliases (case-insensitive):
    ///   all                              ->  every arch this platform builds by default
    ///   v8, a64, arm64, armv8, aarch64   ->  arm64-v8a (Android/OHOS) | arm64 (macOS/iOS)
    ///   v7, a32, arm32, armv7, aarch32   ->  armeabi-v7a (Android/OHOS)
    ///   x64                              ->  x86_64
    ///
    /// If omitted entirely, the same platform defaults apply (equivalent to `--arch all`).
    ///
    /// Examples:
    ///   --arch all          (every default arch — same as omitting the flag)
    ///   --arch v8           (arm64-v8a on Android/OHOS)
    ///   --arch v8,v7,x64    (all three ABIs on Android/OHOS)
    ///   --arch a64,x64      (universal macOS)
    #[arg(long, verbatim_doc_comment)]
    pub arch: Option<String>,

    /// What this project itself produces: a static archive, a shared
    /// library, or both. Distinct from `--linkage`, which controls how
    /// dependencies are integrated into the build.
    ///
    /// * `static` — produce only `.a` / `.lib`
    /// * `shared` — produce only `.so` / `.dylib` / `.dll`
    /// * `all`    — produce both (default)
    #[arg(long = "build-as", value_enum, default_value_t = LinkType::All)]
    pub link_type: LinkType,

    /// C++ runtime to link against (Android and OHOS only).
    ///
    /// * `c++_shared` — link the shared runtime. Consumers must also get
    ///   libc++_shared.so, which is what the stdcomm package distributes.
    /// * `c++_static` — embed the runtime. Publishes under the `-stdembed`
    ///   artifact name and needs no companion runtime.
    ///
    /// Overrides `[android].stl` / `[ohos].stl` in CCGO.toml; defaults to
    /// `c++_shared` when neither is set.
    ///
    /// One invocation produces one flavor, and both flavors currently write to
    /// the same output directory — the second run overwrites the first. To keep
    /// both, move the artifact out between runs:
    ///
    ///   ccgo build android --release
    ///   mv target/release/android/*.aar /somewhere/shared/
    ///   ccgo build android --release --stl c++_static
    #[arg(long, value_enum, verbatim_doc_comment)]
    pub stl: Option<StlKind>,

    /// Per-dependency linkage strategy (overrides CCGO.toml).
    ///
    /// Each `--linkage` value is one of:
    ///
    ///   - `<value>` — project-wide default (overrides `[build].default_dep_linkage`)
    ///   - `<name>=<value>` — single-dep override (overrides `[[dependencies]].linkage`)
    ///   - `<name>=<value>,<...>` — comma-separated list, mixing both shapes
    ///
    /// `<value>` is one of `shared-external`, `static-embedded`, `static-external`.
    /// Repeatable; later wins on duplicate keys (CLI semantics).
    ///
    /// Precedence (highest to lowest):
    ///   1. `--linkage <name>=<value>`                  (CLI per-dep)
    ///   2. `--linkage <value>`                         (CLI default)
    ///   3. `--linkage-on-shared/static <name>=<value>` (CLI build-as per-dep)
    ///   4. `--linkage-on-shared/static <value>`        (CLI build-as default)
    ///   5. `[[dependencies]].<platform>.linkage_on_*`  (toml platform+dep+build-as)
    ///   6. `[[dependencies]].linkage_on_*`             (toml dep+build-as)
    ///   7. `[[dependencies]].<platform>.linkage`       (toml platform+dep)
    ///   8. `[[dependencies]].linkage`                  (toml per-dep)
    ///   9. `[platforms.X].dep_linkage_on_*`            (toml global platform+build-as)
    ///  10. `[build].dep_linkage_on_*`                  (toml global build-as)
    ///  11. `[platforms.X].default_dep_linkage`         (toml global platform)
    ///  12. `[build].default_dep_linkage`               (toml global default)
    ///  13. resolver auto-pick from artifacts           (no preference)
    ///
    /// Useful for size comparisons and quick experiments without editing
    /// CCGO.toml:
    ///
    ///   ccgo build macos --linkage shared-external --release   # compare A
    ///   ccgo build macos --linkage static-embedded --release   # compare B
    ///   du -sh target/release/macos/*/lib                      # see the delta
    ///
    /// Mixed example:
    ///   ccgo build macos --linkage shared-external --linkage stdcomm=static-embedded
    ///   # default = shared-external for everything except stdcomm, which is embedded
    #[arg(long, verbatim_doc_comment)]
    pub linkage: Vec<String>,

    /// Same as `--linkage` but only applies when the consumer builds as **shared**.
    ///
    /// Overrides `[[dependencies]].linkage_on_shared` and
    /// `[build].dep_linkage_on_shared` from CCGO.toml. Useful when
    /// `--build-as all` is active and shared/static consumers need different
    /// dependency linkage.
    ///
    ///   ccgo build android --build-as all \
    ///     --linkage-on-shared shared-external \
    ///     --linkage-on-static static-embedded
    #[arg(long = "linkage-on-shared", verbatim_doc_comment)]
    pub linkage_on_shared: Vec<String>,

    /// Same as `--linkage` but only applies when the consumer builds as **static**.
    ///
    /// Overrides `[[dependencies]].linkage_on_static` and
    /// `[build].dep_linkage_on_static` from CCGO.toml.
    #[arg(long = "linkage-on-static", verbatim_doc_comment)]
    pub linkage_on_static: Vec<String>,

    /// Build all workspace members
    #[arg(long)]
    pub workspace: bool,

    /// Build only the specified package (in a workspace)
    #[arg(long, short = 'p')]
    pub package: Option<String>,

    /// Build using Docker container
    #[arg(long)]
    pub docker: bool,

    /// Automatically use Docker when native build is not possible
    ///
    /// For example, on macOS building for Linux or Windows requires Docker.
    /// This flag will automatically detect and use Docker when needed.
    #[arg(long)]
    pub auto_docker: bool,

    /// Number of parallel jobs
    #[arg(short, long)]
    pub jobs: Option<usize>,

    /// Maximum concurrent Android ABIs (shares the total --jobs budget).
    /// Omit to automatically keep the CPU budget busy across ABIs.
    #[arg(long)]
    pub abi_jobs: Option<std::num::NonZeroUsize>,

    /// Generate IDE project files
    #[arg(long)]
    pub ide_project: bool,

    /// Build in release mode
    #[arg(long)]
    pub release: bool,

    /// Build only native libraries without packaging (AAR/HAR)
    #[arg(long)]
    pub native_only: bool,

    /// Windows toolchain selection.
    ///
    /// `all` (default) builds every toolchain available in the build environment. `msvc`
    /// and `mingw` select a single toolchain and fail if it is unavailable.
    /// Docker builds (`--docker` or `--auto-docker`) support both MinGW and
    /// the xwin-based MSVC toolchain; `all` builds both.
    #[arg(long, value_enum, default_value_t = WindowsToolchain::All)]
    pub toolchain: WindowsToolchain,

    /// Development mode: use pre-built ccgo binary from GitHub releases in Docker builds
    #[arg(long)]
    pub dev: bool,

    /// Features to enable (comma-separated)
    ///
    /// Example: --features networking,advanced
    #[arg(long, short = 'F', value_delimiter = ',')]
    pub features: Vec<String>,

    /// Variant-scoped build flavor (comma-separated).
    ///
    /// Selects the `[variants.<name>]` dependency overlay for this build and,
    /// uppercased, is appended to the archive file name. `--features` does not
    /// affect the name; pass the flavor explicitly here.
    ///
    /// Example: --variant oversea  ->  NAME_ANDROID_SDK-1.0.0-OVERSEA.zip
    #[arg(long, value_delimiter = ',')]
    pub variant: Vec<String>,

    /// Prebuilt C/C++ SDK for KMP; repeat per platform. Overrides [kmp.native_sdks].
    #[arg(long, value_name = "PLATFORM=ZIP_PATH", value_parser = parse_native_sdk)]
    pub native_sdk: Vec<(String, std::path::PathBuf)>,

    /// Do not enable default features
    ///
    /// By default, the features listed in [features].default are enabled.
    /// Use this flag to disable them.
    #[arg(long)]
    pub no_default_features: bool,

    /// Enable all available features
    #[arg(long)]
    pub all_features: bool,

    /// Compiler cache to use (ccache, sccache, auto, none)
    ///
    /// Default: auto - automatically detect and use available cache
    /// Use 'none' to disable caching
    #[arg(long, default_value = "auto")]
    pub cache: String,

    /// Show build analytics summary after build
    ///
    /// Displays timing breakdown, cache statistics, and file metrics.
    /// Analytics data is saved to ~/.ccgo/analytics/ for historical tracking.
    #[arg(long)]
    pub analytics: bool,

    /// Named build profile to use (defined in `[profile.<name>]` in CCGO.toml).
    ///
    /// Profiles are cmake-flag/dep-linkage overlays that compose freely with
    /// `--debug`/`--release` and `--asan`/`--tsan`. The names `debug` and
    /// `release` are reserved — use the mode flags directly.
    ///
    /// When used with an explicit mode flag, the mode flag wins for `release`.
    /// When used alone, the profile's `release` field (if set) determines the mode.
    ///
    /// Path: `ccgo_build/{mode}-{profile}/` or `ccgo_build/{mode}-{profile}-{san}/`
    ///
    /// Example: ccgo build android --release --profile ci --asan
    #[arg(long, verbatim_doc_comment)]
    pub profile: Option<String>,

    /// Enable AddressSanitizer (ASan).
    ///
    /// Injects `-fsanitize=address -fno-omit-frame-pointer` into C/C++ compiler flags and
    /// the matching linker flags. Composes freely with `--debug`/`--release` and `--profile`.
    ///
    /// Output: `ccgo_build/{mode}[-{profile}]-asan/<platform>/`
    ///
    /// If `[profile.asan]` is defined in CCGO.toml, its cmake flags override the built-in
    /// flags (scalars from `[profile.asan]` apply only when `--profile` is not also given).
    /// Mutually exclusive with `--tsan`.
    #[arg(long, conflicts_with = "tsan", verbatim_doc_comment)]
    pub asan: bool,

    /// Enable ThreadSanitizer (TSan).
    ///
    /// Injects `-fsanitize=thread -fno-omit-frame-pointer` into C/C++ compiler flags and
    /// the matching linker flags. Composes freely with `--debug`/`--release` and `--profile`.
    ///
    /// Output: `ccgo_build/{mode}[-{profile}]-tsan/<platform>/`
    ///
    /// If `[profile.tsan]` is defined in CCGO.toml, its cmake flags override the built-in
    /// flags (scalars from `[profile.tsan]` apply only when `--profile` is not also given).
    /// Mutually exclusive with `--asan`.
    #[arg(long, conflicts_with = "asan", verbatim_doc_comment)]
    pub tsan: bool,

    /// Skip automatic dependency fetching before build.
    ///
    /// By default, `ccgo build` automatically runs `ccgo fetch` when any declared
    /// dependency is missing from `.ccgo/deps/`. Pass `--no-fetch` to disable this
    /// behaviour (e.g. in CI where dependencies are pre-installed).
    #[arg(long)]
    pub no_fetch: bool,
}

impl BuildCommand {
    /// Build the current project's release Android AAR for publishing.
    ///
    /// `ccgo publish android` without `--path` uses this instead of invoking the
    /// Gradle publish task: the build produces the AAR, then publish uploads it
    /// directly.
    pub fn for_android_publish(stl: Option<StlKind>) -> Result<Self> {
        #[derive(clap::Parser)]
        struct BuildArgs {
            #[command(flatten)]
            build: BuildCommand,
        }

        let mut args = vec![
            "ccgo".to_string(),
            "android".to_string(),
            "--release".to_string(),
        ];
        if let Some(stl) = stl {
            args.push("--stl".to_string());
            args.push(stl.as_str().to_string());
        }
        <BuildArgs as clap::Parser>::try_parse_from(args)
            .map(|parsed| parsed.build)
            .map_err(|error| anyhow::anyhow!("Failed to prepare Android build: {error}"))
    }

    /// Build the current project's release Windows SDK for publishing.
    pub fn for_windows_publish() -> Result<Self> {
        #[derive(clap::Parser)]
        struct BuildArgs {
            #[command(flatten)]
            build: BuildCommand,
        }

        <BuildArgs as clap::Parser>::try_parse_from([
            "ccgo",
            "windows",
            "--release",
            "--build-as",
            "all",
        ])
        .map(|parsed| parsed.build)
        .map_err(|error| anyhow::anyhow!("Failed to prepare Windows build: {error}"))
    }

    /// Build the current project's release KMP SDK for publishing.
    pub fn for_kmp_publish() -> Result<Self> {
        #[derive(clap::Parser)]
        struct BuildArgs {
            #[command(flatten)]
            build: BuildCommand,
        }

        <BuildArgs as clap::Parser>::try_parse_from(["ccgo", "kmp", "--release"])
            .map(|parsed| parsed.build)
            .map_err(|error| anyhow::anyhow!("Failed to prepare KMP build: {error}"))
    }

    /// Check if a platform can be built natively on the current host
    fn can_build_natively(target: &BuildTarget) -> bool {
        let host_os = std::env::consts::OS;

        match target {
            // All/Apple/Kmp/Conan are meta-targets, check individual platforms
            BuildTarget::All | BuildTarget::Apple | BuildTarget::Kmp | BuildTarget::Conan => true,

            // Linux can only be built natively on Linux
            BuildTarget::Linux => host_os == "linux",

            // Windows can only be built natively on Windows
            BuildTarget::Windows => host_os == "windows",

            // Apple platforms can only be built on macOS (Xcode required)
            BuildTarget::Macos | BuildTarget::Ios | BuildTarget::Tvos | BuildTarget::Watchos => {
                host_os == "macos"
            }

            // Android can be built on any platform with NDK
            BuildTarget::Android => true,

            // OHOS can be built on any platform with OHOS SDK
            BuildTarget::Ohos => true,

            // OpenWrt requires musl cross-compilers — only native on Linux with toolchains installed
            BuildTarget::Openwrt => host_os == "linux",
        }
    }

    /// Determine if Docker should be used for this build
    fn should_use_docker(&self, target: &BuildTarget) -> bool {
        // Explicit --docker flag always uses Docker
        if self.docker {
            return true;
        }

        // --auto-docker enables automatic Docker detection
        if self.auto_docker && !Self::can_build_natively(target) {
            return true;
        }

        false
    }

    /// Apply profile scalar overrides to build options.
    ///
    /// Mode (release vs debug) is always determined by the `--release` CLI flag alone —
    /// a profile's `release` field never overrides it. All other scalars (link_type, jobs,
    /// features) are applied from the named profile, then from the sanitizer user-profile
    /// when no named profile is active.
    fn apply_profile_scalars(
        mut options: BuildOptions,
        config: &crate::config::CcgoConfig,
        cmd: &Self,
    ) -> Result<BuildOptions> {
        // "debug" and "release" are reserved — they are mode flags, not profile names.
        if let Some(ref pname) = options.profile_name {
            if matches!(pname.as_str(), "debug" | "release") {
                anyhow::bail!(
                    "'--profile {pname}' is reserved; use --release (or omit for debug) instead"
                );
            }
        }

        // Apply non-mode scalars from named profile.
        if let Some(ref pname) = options.profile_name {
            let rp = crate::builder::profile::resolve_profile(pname, &config.profile)
                .map_err(|e| anyhow::anyhow!("{e}"))?;
            // release intentionally not applied — mode is CLI-only.
            if let Some(ref prof_lt) = rp.link_type {
                if cmd.link_type == LinkType::All {
                    options.link_type = prof_lt.clone();
                }
            }
            if options.jobs.is_none() {
                if let Some(j) = rp.jobs {
                    options.jobs = Some(j as usize);
                }
            }
            if !rp.features.is_empty() {
                let mut merged = rp.features;
                merged.extend(options.features.iter().cloned());
                options.features = merged;
            }
        }

        // Apply non-mode scalars from sanitizer user-profile when no named profile is active.
        if options.profile_name.is_none() {
            if let Some(ref san) = options.sanitizer {
                if let Ok(rp) =
                    crate::builder::profile::resolve_profile(san.name(), &config.profile)
                {
                    // release intentionally not applied — mode is CLI-only.
                    if let Some(ref prof_lt) = rp.link_type {
                        if cmd.link_type == LinkType::All {
                            options.link_type = prof_lt.clone();
                        }
                    }
                    if options.jobs.is_none() {
                        if let Some(j) = rp.jobs {
                            options.jobs = Some(j as usize);
                        }
                    }
                    if !rp.features.is_empty() {
                        let mut merged = rp.features;
                        merged.extend(options.features.iter().cloned());
                        options.features = merged;
                    }
                }
            }
        }

        Ok(options)
    }

    /// Create build options from command arguments
    fn create_build_options(&self, verbose: bool) -> Result<BuildOptions> {
        let architectures = self
            .arch
            .clone()
            .map(|s| parse_arch_arg(&s, &self.target))
            .unwrap_or_default();

        let use_docker = self.should_use_docker(&self.target);
        let (linkage_default, linkage_overrides) = parse_linkage_arg(&self.linkage)?;
        let (linkage_on_shared_default, linkage_on_shared_overrides) =
            parse_linkage_arg(&self.linkage_on_shared)
                .map_err(|e| anyhow::anyhow!("--linkage-on-shared: {e}"))?;
        let (linkage_on_static_default, linkage_on_static_overrides) =
            parse_linkage_arg(&self.linkage_on_static)
                .map_err(|e| anyhow::anyhow!("--linkage-on-static: {e}"))?;

        // --linkage-on-shared must not contain static-external (invalid for shared consumers)
        {
            use crate::config::Linkage;
            let check = |v: Option<Linkage>, label: &str| -> anyhow::Result<()> {
                if v == Some(Linkage::StaticExternal) {
                    anyhow::bail!(
                        "--linkage-on-shared {label}: \"static-external\" is not valid for a \
                         shared consumer. Use \"shared-external\" or \"static-embedded\"."
                    );
                }
                Ok(())
            };
            check(linkage_on_shared_default, "<value>")?;
            for (name, &val) in &linkage_on_shared_overrides {
                check(Some(val), &format!("{name}=<value>"))?;
            }
        }

        let invocation_dir = std::env::current_dir()?;
        let native_sdks = self
            .native_sdk
            .iter()
            .map(|(platform, path)| (platform.clone(), invocation_dir.join(path)))
            .collect();
        Ok(BuildOptions {
            target: self.target.clone(),
            architectures,
            link_type: self.link_type.clone(),
            use_docker,
            auto_docker: self.auto_docker,
            jobs: self.jobs,
            abi_jobs: self.abi_jobs.map_or(0, |n| n.get()),
            ide_project: self.ide_project,
            release: self.release,
            stl: self.stl.as_ref().map(|s| s.as_str().to_string()),
            native_only: self.native_only,
            toolchain: self.toolchain,
            verbose,
            dev: self.dev,
            no_fetch: self.no_fetch,
            features: self.features.clone(),
            variants: self.variant.clone(),
            native_sdks,
            use_default_features: !self.no_default_features,
            all_features: self.all_features,
            cache: Some(self.cache.clone()),
            analytics: self.analytics,
            linkage_default,
            linkage_overrides,
            linkage_on_shared_default,
            linkage_on_shared_overrides,
            linkage_on_static_default,
            linkage_on_static_overrides,
            profile_name: self.profile.clone(),
            sanitizer: if self.asan {
                Some(crate::builder::sanitizer::SanitizerKind::Address)
            } else if self.tsan {
                Some(crate::builder::sanitizer::SanitizerKind::Thread)
            } else {
                None
            },
        })
    }

    /// Handle Docker build execution
    fn handle_docker_build(
        &self,
        ctx: BuildContext,
        package: &crate::config::PackageConfig,
        verbose: bool,
    ) -> Result<()> {
        use crate::builder::docker::DockerBuilder;

        // 先算好：ctx 在后面会被移走，而 build_info 需要这个值
        let resolved_stl = crate::builder::resolve_stl(
            ctx.options.stl.as_deref(),
            ctx.config.android.as_ref().and_then(|a| a.stl.as_deref()),
        );

        match self.target {
            BuildTarget::All | BuildTarget::Apple | BuildTarget::Kmp | BuildTarget::Conan => {
                if self.auto_docker {
                    eprintln!(
                        "ℹ Auto-docker with '{}' will build each platform with Docker as needed",
                        self.target
                    );
                    Ok(())
                } else {
                    bail!(
                        "Docker builds are not supported for '{}' target.\n\n\
                         Docker builds support: linux, windows, macos, ios, tvos, watchos, android\n\
                         Build these platforms individually with --docker flag.\n\
                         Or use --auto-docker to automatically use Docker when needed.",
                        self.target
                    )
                }
            }
            _ => {
                let docker_project_root = ctx.project_root.clone();
                let cache_tool = ctx.compiler_cache().ok().flatten().map(|c| c.tool_name().to_string());
                let jobs = ctx.jobs();

                let docker_builder = DockerBuilder::new(ctx)?;
                let result = docker_builder.execute()?;

                Self::print_results(
                    &package.name,
                    &package.version,
                    &self.target.to_string(),
                    &docker_project_root,
                    &[result],
                    verbose,
                    self.analytics,
                    cache_tool.as_deref(),
                    jobs,
                    &resolved_stl,
                    None,
                );
                Ok(())
            }
        }
    }

    /// Execute native build (non-Docker)
    fn execute_native_build(
        &self,
        ctx: &BuildContext,
        package: &crate::config::PackageConfig,
        verbose: bool,
    ) -> Result<Vec<BuildResult>> {
        if crate::builder::bazel::is_enabled(&ctx.config) {
            let results = self.execute_build_by_target(ctx)?;
            Self::print_results(
                &package.name,
                &package.version,
                &self.target.to_string(),
                &ctx.project_root,
                &results,
                verbose,
                self.analytics,
                None,
                ctx.jobs(),
                "",
                None,
            );
            return Ok(results);
        }
        if let Some(cmake_dir) = ctx.ccgo_cmake_dir() {
            if verbose {
                eprintln!("Using CCGO cmake directory: {}", cmake_dir.display());
            }
        } else {
            eprintln!(
                "Warning: CCGO cmake directory not found. Set CCGO_CMAKE_DIR environment variable \
                 or install the ccgo package."
            );
        }

        let cache_tool = ctx.compiler_cache()?.map(|c| c.tool_name().to_string());
        let jobs = ctx.jobs();
        eprintln!(
            "Compile parallelism: requested={}, effective={jobs} (bounded by available CPUs)",
            ctx.options
                .jobs
                .map_or_else(|| "auto".to_string(), |n| n.to_string())
        );

        let results = match self.target {
            BuildTarget::All => build_all(ctx)?,
            BuildTarget::Apple => build_apple(ctx)?,
            _ => {
                let builder = get_builder(&self.target)?;
                vec![builder.build(ctx)?]
            }
        };

        Self::print_results(
            &package.name,
            &package.version,
            &self.target.to_string(),
            &ctx.project_root,
            &results,
            verbose,
            self.analytics,
            cache_tool.as_deref(),
            jobs,
            &crate::builder::resolve_stl(
                ctx.options.stl.as_deref(),
                ctx.config.android.as_ref().and_then(|a| a.stl.as_deref()),
            ),
            Some(ctx.timings.report(false, Some(true))),
        );

        Ok(results)
    }

    /// Execute the build command
    pub fn execute(self, verbose: bool) -> Result<()> {
        self.build_artifacts(verbose).map(|_| ())
    }

    /// Build the current project and return the produced artifacts.
    ///
    /// Publishing uses this to build an AAR and upload it directly, without the
    /// Gradle publish task.
    pub fn build_artifacts(self, verbose: bool) -> Result<Vec<BuildResult>> {
        let mut command_timer = crate::builder::timing::CommandTimer::start();
        let current_dir = std::env::current_dir()?;

        if self.try_execute_workspace_build(&current_dir, verbose)? {
            command_timer.success = Some(true);
            return Ok(Vec::new());
        }

        let config = CcgoConfig::load()?;
        self.validate_backend(&config)?;
        let project_root = current_dir;
        let package = config.require_package()?.clone();
        self.initialize_performance_report(&project_root, &config, &mut command_timer);

        if !self.no_fetch {
            crate::commands::fetch::auto_fetch_if_needed(
                &project_root,
                &config,
                &self.variant,
                verbose,
            )?;
        }

        crate::utils::ide::update_ide_ignores(&project_root, config.build_dir_name())?;

        if verbose {
            eprintln!("Building {} for {} platform...", package.name, self.target);
        }

        let use_docker = self.should_use_docker(&self.target);

        if self.auto_docker && use_docker && !self.docker {
            let host_os = std::env::consts::OS;
            eprintln!(
                "🐳 Auto-docker: {} cannot be built natively on {} - using Docker",
                self.target, host_os
            );
        }

        let options = self.create_build_options(verbose)?;
        let options = Self::apply_profile_scalars(options, &config, &self)?;
        let mut ctx = BuildContext::new(project_root, config, options);
        ctx.timings = command_timer.timings.clone();
        ctx.timings.set_effective_jobs(ctx.jobs());

        if use_docker {
            self.handle_docker_build(ctx, &package, verbose)?;
            command_timer.success = Some(true);
            return Ok(Vec::new());
        }

        let result = self.execute_native_build(&ctx, &package, verbose);
        command_timer.success = Some(result.is_ok());
        result
    }

    /// Run the workspace build path when requested, returning `true` when it ran.
    fn try_execute_workspace_build(&self, current_dir: &Path, verbose: bool) -> Result<bool> {
        if self.workspace || self.package.is_some() {
            self.execute_workspace_build(current_dir, verbose)?;
            return Ok(true);
        }

        if Workspace::is_workspace(current_dir) {
            eprintln!(
                "ℹ️  In workspace root. Use --workspace to build all members, \
                 or --package <name> to build a specific member."
            );
        }

        Ok(false)
    }

    fn initialize_performance_report(
        &self,
        project_root: &Path,
        config: &CcgoConfig,
        timer: &mut crate::builder::timing::CommandTimer,
    ) {
        let build_dir = project_root.join(config.build_dir_name());
        let docker = self.should_use_docker(&self.target);
        let machine = crate::builder::machine::MachineSnapshot::collect(
            project_root,
            &build_dir,
            docker,
        );
        machine.print();
        timer.timings.set_machine(machine, self.jobs);
        timer.report_path = Some(build_dir.join("meta").join(format!(
            "build-performance-{}-{}.json",
            chrono::Utc::now().format("%Y%m%dT%H%M%S%.9f"),
            std::process::id()
        )));
        if docker {
            eprintln!("  Resource snapshot scope: ccgo caller host, not the Docker build container");
        }
    }

    /// Execute build for workspace members
    fn execute_workspace_build(&self, current_dir: &Path, verbose: bool) -> Result<()> {
        // Find workspace root
        let workspace_root = find_workspace_root(current_dir)?.ok_or_else(|| {
            anyhow::anyhow!(
                "Not in a workspace. Use --workspace or --package only within a workspace."
            )
        })?;

        // Load workspace
        let workspace = Workspace::load(&workspace_root)?;

        if verbose {
            workspace.print_summary();
        }

        // Determine which members to build
        let members_to_build = if let Some(ref package_name) = self.package {
            // Build specific package
            let member = workspace.get_member(package_name).ok_or_else(|| {
                anyhow::anyhow!(
                    "Package '{}' not found in workspace. Available: {}",
                    package_name,
                    workspace.members.names().join(", ")
                )
            })?;
            vec![member]
        } else {
            // Build default members (or all if no default_members specified)
            workspace.default_members()
        };

        if members_to_build.is_empty() {
            bail!("No workspace members to build");
        }

        eprintln!("\n{}", "=".repeat(80));
        eprintln!(
            "CCGO Workspace Build - Building {} member(s)",
            members_to_build.len()
        );
        eprintln!("{}", "=".repeat(80));

        let mut all_results: Vec<(String, Vec<BuildResult>)> = Vec::new();
        let mut failed_members: Vec<String> = Vec::new();

        for member in members_to_build {
            eprintln!("\n📦 Building {} ({})...", member.name, member.version);
            eprintln!("{}", "-".repeat(60));

            // Execute build in member's directory
            match self.build_member(&workspace_root, member, verbose) {
                Ok(results) => {
                    all_results.push((member.name.clone(), results));
                }
                Err(e) => {
                    eprintln!("   ✗ Failed to build {}: {}", member.name, e);
                    failed_members.push(member.name.clone());
                }
            }
        }

        // Print summary
        eprintln!("\n{}", "=".repeat(80));
        eprintln!("Workspace Build Summary");
        eprintln!("{}", "=".repeat(80));

        let success_count = all_results.len();
        let fail_count = failed_members.len();

        eprintln!("\n✓ Successfully built: {}", success_count);
        for (name, results) in &all_results {
            let total_duration: f64 = results.iter().map(|r| r.duration_secs).sum();
            eprintln!("  - {} ({:.2}s)", name, total_duration);
        }

        if !failed_members.is_empty() {
            eprintln!("\n✗ Failed: {}", fail_count);
            for name in &failed_members {
                eprintln!("  - {}", name);
            }
            bail!("{} workspace member(s) failed to build", fail_count);
        }

        Ok(())
    }

    /// Reject unsupported backend options before fetching dependencies or building.
    fn validate_backend(&self, config: &CcgoConfig) -> Result<()> {
        if !crate::builder::bazel::is_enabled(config) {
            return Ok(());
        }
        if self.should_use_docker(&self.target) {
            bail!("Bazel backend currently supports native builds only; Docker is unsupported");
        }
        if self.ide_project || self.profile.is_some() || self.asan || self.tsan {
            bail!("Bazel backend does not support IDE generation or ccgo profiles/sanitizers; use build.bazel.arguments");
        }
        crate::builder::bazel::validate(config, &self.create_build_options(false)?)
    }

    /// Execute build based on target and configured backend.
    fn execute_build_by_target(&self, ctx: &BuildContext) -> Result<Vec<BuildResult>> {
        if crate::builder::bazel::is_enabled(&ctx.config) {
            return Ok(vec![crate::builder::bazel::build(ctx)?]);
        }
        match self.target {
            BuildTarget::All => build_all(ctx),
            BuildTarget::Apple => build_apple(ctx),
            _ => {
                let builder = get_builder(&self.target)?;
                Ok(vec![builder.build(ctx)?])
            }
        }
    }

    /// Execute Docker or native build for workspace member
    ///
    /// Takes `ctx` by value so it can be handed to `DockerBuilder::new`,
    /// which stores the context internally. Native paths only need a
    /// borrow, so we pass `&ctx` through to `execute_build_by_target`.
    fn execute_member_build(&self, ctx: BuildContext) -> Result<Vec<BuildResult>> {
        if self.should_use_docker(&self.target) {
            use crate::builder::docker::DockerBuilder;

            match self.target {
                BuildTarget::All | BuildTarget::Apple | BuildTarget::Kmp | BuildTarget::Conan => {
                    self.execute_build_by_target(&ctx)
                }
                _ => {
                    let docker_builder = DockerBuilder::new(ctx)?;
                    Ok(vec![docker_builder.execute()?])
                }
            }
        } else {
            self.execute_build_by_target(&ctx)
        }
    }

    /// Build a single workspace member
    fn build_member(
        &self,
        workspace_root: &Path,
        member: &crate::workspace::WorkspaceMember,
        verbose: bool,
    ) -> Result<Vec<BuildResult>> {
        let member_path = workspace_root.join(&member.name);
        let config_path = member_path.join("CCGO.toml");
        let config = CcgoConfig::load_from(&config_path)?;
        self.validate_backend(&config)?;
        let package = config.require_package()?.clone();

        if !self.no_fetch {
            crate::commands::fetch::auto_fetch_if_needed(
                &member_path,
                &config,
                &self.variant,
                verbose,
            )?;
        }

        let options = self.create_build_options(verbose)?;
        let options = Self::apply_profile_scalars(options, &config, self)?;
        // 先算好：config 随后被移进 BuildContext
        let resolved_stl = crate::builder::resolve_stl(
            self.stl.as_ref().map(|s| s.as_str()),
            config.android.as_ref().and_then(|a| a.stl.as_deref()),
        );
        let ctx = BuildContext::new(member_path.clone(), config, options);

        let cache = if crate::builder::bazel::is_enabled(&ctx.config) {
            None
        } else if ctx.options.use_docker {
            ctx.compiler_cache().ok().flatten()
        } else {
            ctx.compiler_cache()?
        };
        let cache_tool = cache.map(|c| c.tool_name().to_string());
        let jobs = ctx.jobs();

        let results = self.execute_member_build(ctx)?;

        Self::print_results(
            &package.name,
            &package.version,
            &self.target.to_string(),
            &member_path,
            &results,
            verbose,
            self.analytics,
            cache_tool.as_deref(),
            jobs,
            &resolved_stl,
            None,
        );

        Ok(results)
    }

    /// Print archive tree for a single result
    fn print_archive_tree(result: &BuildResult) {
        if let Err(e) = crate::builder::archive::print_zip_tree(&result.sdk_archive, "      ") {
            eprintln!("      Warning: Failed to print archive contents: {}", e);
        }

        if let Some(symbols_path) = &result.symbols_archive {
            eprintln!("\n      Symbols archive:");
            if let Err(e) = crate::builder::archive::print_zip_tree(symbols_path, "      ") {
                eprintln!(
                    "      Warning: Failed to print symbols archive contents: {}",
                    e
                );
            }
        }

        if let Some(archive_path) = &result.aar_archive {
            let archive_type = if archive_path.extension().is_some_and(|e| e == "har") {
                "HAR"
            } else {
                "AAR"
            };
            eprintln!("\n      {} contents:", archive_type);
            if let Err(e) = crate::builder::archive::print_zip_tree(archive_path, "      ") {
                eprintln!(
                    "      Warning: Failed to print {} contents: {}",
                    archive_type, e
                );
            }
        }
    }

    /// Print result details for a single build
    fn print_result_details(result: &BuildResult) {
        let is_ide_project = result.sdk_archive.is_dir();

        if is_ide_project {
            eprintln!("  IDE Project: {}", result.sdk_archive.display());
        } else {
            eprintln!("  SDK: {}", result.sdk_archive.display());
            if let Some(symbols) = &result.symbols_archive {
                eprintln!("  Symbols: {}", symbols.display());
            }
            if let Some(aar) = &result.aar_archive {
                eprintln!("  AAR: {}", aar.display());
            }
            Self::print_archive_tree(result);
        }
    }

    /// Print build results summary
    #[allow(clippy::too_many_arguments)]
    fn print_results(
        lib_name: &str,
        version: &str,
        platform: &str,
        project_root: &Path,
        results: &[BuildResult],
        verbose: bool,
        show_analytics: bool,
        cache_tool: Option<&str>,
        jobs: usize,
        android_stl: &str,
        performance: Option<crate::builder::timing::PerformanceReport>,
    ) {
        let total_duration: f64 = results.iter().map(|r| r.duration_secs).sum();

        if results.is_empty() {
            eprintln!("No builds completed.");
            return;
        }

        if verbose {
            eprintln!("\n=== Build Summary ===");
            for result in results {
                eprintln!(
                    "  {} ({:.2}s): {}",
                    result.architectures.join(", "),
                    result.duration_secs,
                    result.sdk_archive.display()
                );
            }
        }

        let mut build_info =
            create_build_info_full(lib_name, version, platform, project_root, android_stl);
        build_info.performance = performance.clone();
        print_build_info_json(&build_info);

        eprintln!(
            "\n✓ {} built successfully in {:.2}s",
            lib_name, total_duration
        );

        for result in results {
            Self::print_result_details(result);
        }

        if show_analytics {
            Self::collect_and_display_analytics(
                lib_name,
                platform,
                project_root,
                results,
                cache_tool,
                jobs,
                performance,
            );
        }
    }

    /// Collect and display build analytics
    fn collect_and_display_analytics(
        lib_name: &str,
        platform: &str,
        project_root: &Path,
        results: &[BuildResult],
        cache_tool: Option<&str>,
        jobs: usize,
        performance: Option<crate::builder::timing::PerformanceReport>,
    ) {
        let total_duration: f64 = results.iter().map(|r| r.duration_secs).sum();
        let _all_archs: Vec<String> = results
            .iter()
            .flat_map(|r| r.architectures.clone())
            .collect();

        // Collect file statistics
        let src_dir = project_root.join("src");
        let (source_files, header_files) = count_files(&src_dir).unwrap_or((0, 0));

        // Get artifact size (use first result's SDK archive)
        let artifact_size = results
            .first()
            .map(|r| get_artifact_size(&r.sdk_archive).unwrap_or(0))
            .unwrap_or(0);

        let file_stats = FileStats {
            source_files,
            header_files,
            total_lines: 0, // Would need to count lines
            artifact_size_bytes: artifact_size,
        };

        // Get cache statistics
        let cache_stats = cache_tool
            .and_then(|tool| get_cache_stats(Some(tool)))
            .unwrap_or(CacheStats {
                tool: cache_tool.map(|s| s.to_string()),
                hits: 0,
                misses: 0,
                hit_rate: 0.0,
            });

        // Create analytics record
        let analytics = BuildAnalytics {
            performance,
            project: lib_name.to_string(),
            platform: platform.to_string(),
            timestamp: chrono::Local::now().to_rfc3339(),
            total_duration_secs: total_duration,
            phases: Vec::new(), // Phase timing would require deeper integration
            cache_stats,
            file_stats,
            parallel_jobs: jobs,
            peak_memory_mb: None,
            success: true,
            error_count: 0,
            warning_count: 0,
        };

        // Save analytics to history
        if let Err(e) = analytics.save() {
            eprintln!("\n⚠️  Failed to save build analytics: {}", e);
        }

        // Display analytics summary
        analytics.print_summary();

        // Show historical comparison if available
        if let Ok(Some(avg)) = BuildAnalytics::average_build_time(lib_name) {
            let diff = total_duration - avg;
            let pct = (diff / avg) * 100.0;
            if diff.abs() > 0.5 {
                if diff > 0.0 {
                    eprintln!(
                        "📊 This build was {:.1}s ({:.1}%) slower than average ({:.2}s)",
                        diff, pct, avg
                    );
                } else {
                    eprintln!(
                        "📊 This build was {:.1}s ({:.1}%) faster than average ({:.2}s)",
                        diff.abs(),
                        pct.abs(),
                        avg
                    );
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Linkage;

    #[test]
    fn android_publish_builds_a_release_aar_with_the_requested_stl() {
        let command = BuildCommand::for_android_publish(Some(StlKind::CxxStatic)).unwrap();
        assert_eq!(command.target, BuildTarget::Android);
        assert!(command.release);
        assert!(!command.native_only);
        assert_eq!(command.stl, Some(StlKind::CxxStatic));
    }

    #[test]
    fn build_as_accepts_all_and_legacy_both_alias() {
        #[derive(clap::Parser)]
        struct BuildArgs {
            #[command(flatten)]
            build: BuildCommand,
        }

        for value in ["all", "both"] {
            let command =
                <BuildArgs as clap::Parser>::try_parse_from(["ccgo", "linux", "--build-as", value])
                    .unwrap()
                    .build;
            assert_eq!(command.link_type, LinkType::All, "--build-as {value}");
        }
    }

    #[test]
    fn build_all_accepts_release_and_auto_docker() {
        #[derive(clap::Parser)]
        struct BuildArgs {
            #[command(flatten)]
            build: BuildCommand,
        }

        let command = <BuildArgs as clap::Parser>::try_parse_from([
            "ccgo",
            "all",
            "--release",
            "--auto-docker",
        ])
        .unwrap()
        .build;

        assert_eq!(command.target, BuildTarget::All);
        assert!(command.release);
        assert!(command.auto_docker);
    }

    #[test]
    fn toolchain_defaults_to_all_and_parses_explicit_values() {
        #[derive(clap::Parser)]
        struct BuildArgs {
            #[command(flatten)]
            build: BuildCommand,
        }

        let default = <BuildArgs as clap::Parser>::try_parse_from(["ccgo", "windows"])
            .unwrap()
            .build
            .toolchain;
        assert_eq!(default, WindowsToolchain::All);

        for (value, expected) in [
            ("all", WindowsToolchain::All),
            ("msvc", WindowsToolchain::Msvc),
            ("mingw", WindowsToolchain::Mingw),
        ] {
            let parsed = <BuildArgs as clap::Parser>::try_parse_from([
                "ccgo",
                "windows",
                "--toolchain",
                value,
            ])
            .unwrap()
            .build
            .toolchain;
            assert_eq!(parsed, expected, "--toolchain {value}");
        }

        assert!(
            <BuildArgs as clap::Parser>::try_parse_from(["ccgo", "windows", "--toolchain", "auto"])
                .is_err(),
            "`auto` must no longer be accepted"
        );
    }

    #[test]
    fn parse_linkage_arg_empty_input_is_noop() {
        let (default, per_dep) = parse_linkage_arg(&[]).unwrap();
        assert_eq!(default, None);
        assert!(per_dep.is_empty());
    }

    #[test]
    fn parse_linkage_arg_bare_value_sets_default() {
        let (default, per_dep) = parse_linkage_arg(&["shared-external".to_string()]).unwrap();
        assert_eq!(default, Some(Linkage::SharedExternal));
        assert!(per_dep.is_empty());
    }

    #[test]
    fn parse_linkage_arg_kv_pair_sets_per_dep() {
        let (default, per_dep) =
            parse_linkage_arg(&["stdcomm=static-embedded".to_string()]).unwrap();
        assert_eq!(default, None);
        assert_eq!(per_dep.get("stdcomm"), Some(&Linkage::StaticEmbedded));
    }

    #[test]
    fn parse_linkage_arg_mixed_default_and_per_dep() {
        let (default, per_dep) = parse_linkage_arg(&[
            "shared-external".to_string(),
            "stdcomm=static-embedded".to_string(),
        ])
        .unwrap();
        assert_eq!(default, Some(Linkage::SharedExternal));
        assert_eq!(per_dep.get("stdcomm"), Some(&Linkage::StaticEmbedded));
    }

    #[test]
    fn parse_linkage_arg_comma_separated_list() {
        let (default, per_dep) =
            parse_linkage_arg(&["stdcomm=static-embedded,foundrycomm=shared-external".to_string()])
                .unwrap();
        assert_eq!(default, None);
        assert_eq!(per_dep.get("stdcomm"), Some(&Linkage::StaticEmbedded));
        assert_eq!(per_dep.get("foundrycomm"), Some(&Linkage::SharedExternal));
    }

    #[test]
    fn parse_linkage_arg_last_wins_on_duplicate_key() {
        let (_, per_dep) = parse_linkage_arg(&[
            "stdcomm=shared-external".to_string(),
            "stdcomm=static-embedded".to_string(),
        ])
        .unwrap();
        assert_eq!(per_dep.get("stdcomm"), Some(&Linkage::StaticEmbedded));
    }

    #[test]
    fn parse_linkage_arg_last_wins_on_duplicate_default() {
        let (default, _) =
            parse_linkage_arg(&["shared-external".to_string(), "static-embedded".to_string()])
                .unwrap();
        assert_eq!(default, Some(Linkage::StaticEmbedded));
    }

    #[test]
    fn parse_linkage_arg_rejects_invalid_value() {
        let err = parse_linkage_arg(&["wibble".to_string()]).unwrap_err();
        assert!(err.to_string().contains("wibble"));
    }

    #[test]
    fn parse_linkage_arg_rejects_disallowed_shared_embedded() {
        let err = parse_linkage_arg(&["shared-embedded".to_string()]).unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("shared-embedded"));
        assert!(msg.contains("invalid"));
    }

    #[test]
    fn parse_linkage_arg_rejects_empty_dep_name() {
        let err = parse_linkage_arg(&["=shared-external".to_string()]).unwrap_err();
        assert!(err.to_string().contains("empty dependency name"));
    }

    #[test]
    fn parse_linkage_arg_rejects_invalid_per_dep_value() {
        let err = parse_linkage_arg(&["stdcomm=wibble".to_string()]).unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("stdcomm"));
        assert!(msg.contains("wibble"));
    }

    #[test]
    fn parse_linkage_arg_skips_empty_tokens_in_list() {
        // Trailing/leading commas should be tolerated.
        let (default, per_dep) = parse_linkage_arg(&[",shared-external,,".to_string()]).unwrap();
        assert_eq!(default, Some(Linkage::SharedExternal));
        assert!(per_dep.is_empty());
    }
}
