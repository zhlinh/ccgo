# CCGO.toml 配置参考

> 版本：v3.1.0 | 更新时间：2026-01-21

本文档提供 `CCGO.toml` 配置文件的完整参考，该文件控制 CCGO 中 C++ 跨平台项目的所有方面。

## 目录

1. [概述](#概述)
2. [文件结构](#文件结构)
3. [Package 部分](#package-部分)
4. [Workspace 部分](#workspace-部分)
5. [依赖项](#依赖项)
6. [特性](#特性)
7. [构建配置](#构建配置)
8. [平台配置](#平台配置)
9. [二进制和示例目标](#二进制和示例目标)
10. [发布配置](#发布配置)
11. [完整示例](#完整示例)

---

## 概述

CCGO 使用基于 TOML 的配置文件，类似于 Rust 项目的 Cargo.toml。`CCGO.toml` 文件应放置在项目的根目录中。

### 基本要求

每个 `CCGO.toml` 必须包含以下**至少一项**：
- `[package]` 部分 - 用于单个包/库
- `[workspace]` 部分 - 用于管理多个相关包

配置可以同时包含两个部分（工作区根目录也是一个包）。

---

## 文件结构

### 最小包配置

```toml
[package]
name = "mylib"
version = "1.0.0"
```

### 最小工作区配置

```toml
[workspace]
members = ["core", "utils"]
```

---

## Package 部分

`[package]` 部分定义单个包的元数据。

### 字段

| 字段 | 类型 | 必需 | 描述 |
|------|------|------|------|
| `name` | 字符串 | **是** | 包名称（必须是有效的 C++ 标识符）|
| `version` | 字符串 | **是** | 语义化版本（例如 "1.0.0"）|
| `description` | 字符串 | 否 | 包的简要描述 |
| `authors` | 字符串数组 | 否 | 作者列表 |
| `license` | 字符串 | 否 | SPDX 许可证标识符（例如 "MIT"、"Apache-2.0"）|
| `repository` | 字符串 | 否 | Git 仓库 URL |

### 示例

```toml
[package]
name = "mylib"
version = "1.2.3"
description = "我的超棒 C++ 库"
authors = ["张三 <zhangsan@example.com>", "李四"]
license = "MIT"
repository = "https://github.com/user/mylib"
```

### 旧版别名

为了向后兼容，`[project]` 被接受为 `[package]` 的别名：

```toml
[project]  # 与 [package] 相同
name = "mylib"
version = "1.0.0"
```

---

## Workspace 部分

`[workspace]` 部分使管理多个相关包成为可能。

### 字段

| 字段 | 类型 | 必需 | 描述 |
|------|------|------|------|
| `members` | 字符串数组 | **是** | 工作区成员路径（支持 glob 模式）|
| `exclude` | 字符串数组 | 否 | 要排除的路径 |
| `resolver` | 字符串 | 否 | 依赖解析器版本（"1" 或 "2"，默认："1"）|
| `default_members` | 字符串数组 | 否 | 工作区命令的默认成员 |

### 工作区依赖

可以定义工作区级别的依赖并由成员继承：

```toml
[[workspace.dependencies]]
name = "fmt"
version = "^10.0"
git = "https://github.com/fmtlib/fmt.git"
```

### 成员路径模式

`members` 数组支持 glob 模式：

```toml
[workspace]
members = [
    "core",              # 精确路径
    "utils",             # 精确路径
    "app/*",        # 所有直接子目录
    "plugins/**"         # 所有子目录（递归）
]
exclude = ["app/deprecated"]
```

### 解析器版本

- **"1"**（默认）：旧版解析器
- **"2"**：新解析器，具有更好的特性统一和冲突解决

### 完整工作区示例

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

### 工作区成员继承

成员可以从工作区继承依赖：

**工作区根目录（CCGO.toml）：**
```toml
[workspace]
members = ["core"]

[[workspace.dependencies]]
name = "fmt"
version = "^10.0"
git = "https://github.com/fmtlib/fmt.git"
features = ["std"]
```

**成员（core/CCGO.toml）：**
```toml
[package]
name = "mylib-core"
version = "1.0.0"

[[dependencies]]
name = "fmt"
workspace = true           # 从工作区继承
features = ["extra"]       # 添加额外特性（与工作区特性合并）
```

解析后，成员的 fmt 依赖将具有：
- `version = "^10.0"`（来自工作区）
- `git = "..."`（来自工作区）
- `features = ["std", "extra"]`（已合并）

---

## 依赖项

依赖项使用 `[[dependencies]]` 定义为表数组。

### 依赖来源

CCGO 支持多种依赖来源：

#### 1. 基于版本的依赖（未来）

```toml
[[dependencies]]
name = "fmt"
version = "^10.0"  # 语义化版本要求
```

#### 2. Git 依赖

```toml
[[dependencies]]
name = "spdlog"
version = "^1.12"
git = "https://github.com/gabime/spdlog.git"
branch = "v1.x"    # 可选：特定分支
```

```toml
[[dependencies]]
name = "json"
version = "^3.11"
git = "https://github.com/nlohmann/json.git"
tag = "v3.11.2"    # 可选：特定标签
```

```toml
[[dependencies]]
name = "pinned"
version = "1.0.0"
git = "https://github.com/user/pinned.git"
rev = "abc123"     # 可选：特定提交哈希
```

#### 3. 路径依赖

```toml
[[dependencies]]
name = "local-utils"
version = "1.0.0"
path = "../utils"  # 相对或绝对路径
```

### 依赖字段

| 字段 | 类型 | 必需 | 描述 |
|------|------|------|------|
| `name` | 字符串 | **是** | 依赖名称 |
| `version` | 字符串 | 条件 | 版本要求（除非 `workspace = true` 则必需）|
| `git` | 字符串 | 否 | Git 仓库 URL |
| `branch` | 字符串 | 否 | Git 分支名称 |
| `tag` | 字符串 | 否 | Git 标签 |
| `rev` | 字符串 | 否 | Git 修订版本（提交哈希）|
| `path` | 字符串 | 否 | 本地文件路径 |
| `optional` | 布尔值 | 否 | 依赖是否可选（默认：false）|
| `features` | 字符串数组 | 否 | 为此依赖启用的特性 |
| `default_features` | 布尔值 | 否 | 是否启用默认特性（默认：true）|
| `workspace` | 布尔值 | 否 | 从工作区依赖继承（默认：false）|

### 版本要求

CCGO 支持语义化版本范围：

| 语法 | 含义 | 示例 |
|------|------|------|
| `^1.2.3` | 与 1.2.3 兼容（>=1.2.3, <2.0.0）| `^10.0` |
| `~1.2.3` | 合理接近 1.2.3（>=1.2.3, <1.3.0）| `~1.12.0` |
| `>=1.2.3` | 大于或等于 | `>=1.0,<2.0` |
| `1.2.*` | 通配符版本 | `1.*` |
| `1.2.3` | 精确版本 | `10.2.1` |

### 可选依赖

可选依赖仅在特性启用时包含：

```toml
[[dependencies]]
name = "http-client"
version = "^1.0"
optional = true  # 仅在特性启用时包含

[features]
networking = ["http-client"]  # 启用可选依赖的特性
```

### 依赖特性

为依赖启用特定特性：

```toml
[[dependencies]]
name = "serde"
version = "^1.0"
features = ["derive", "std"]
default_features = false  # 禁用默认特性
```

### 工作区依赖继承

成员可以从工作区继承依赖：

```toml
[[dependencies]]
name = "fmt"
workspace = true              # 必需：从工作区继承
features = ["extra-feature"]  # 可选：添加额外特性
```

### 完整依赖示例

```toml
# 来自 git 的常规依赖
[[dependencies]]
name = "fmt"
version = "^10.0"
git = "https://github.com/fmtlib/fmt.git"
tag = "10.2.1"

# 本地路径依赖
[[dependencies]]
name = "utils"
version = "1.0.0"
path = "../shared/utils"

# 特性的可选依赖
[[dependencies]]
name = "openssl"
version = "^1.1"
optional = true

# 带特性的依赖
[[dependencies]]
name = "spdlog"
version = "^1.12"
features = ["std", "fmt_external"]
default_features = false

# 工作区继承的依赖
[[dependencies]]
name = "googletest"
workspace = true
```

---

## 特性

`[features]` 部分定义条件编译和可选依赖。

### 默认特性

```toml
[features]
default = ["std"]  # 默认启用的特性
```

### 特性定义

特性可以依赖于：
1. 其他特性
2. 可选依赖名称
3. 依赖特性语法（`dep/feature`）

```toml
[features]
default = ["std"]
std = []                           # 空特性（只是一个标志）
networking = ["http-client"]       # 启用可选依赖
advanced = ["networking", "async"] # 依赖于其他特性
full = ["networking", "advanced"]  # 传递依赖
derive = ["serde/derive"]          # 在依赖中启用特性
```

### 特性解析

特性递归解析：

```toml
[features]
default = ["std"]
std = []
networking = ["http-client"]
advanced = ["networking"]  # 也启用 "http-client"
full = ["advanced"]        # 启用 "advanced"、"networking" 和 "http-client"
```

### 使用特性

#### 构建时启用特性：

```bash
ccgo build android --features networking,advanced
```

#### 禁用默认特性：

```bash
ccgo build ios --no-default-features
```

#### 启用特定特性而不启用默认特性：

```bash
ccgo build linux --no-default-features --features networking
```

### 完整特性示例

```toml
[features]
default = ["std"]
std = []
networking = ["http-client", "tls"]
async = ["async-runtime"]
full = ["networking", "async", "logging"]
logging = ["spdlog-dep"]

# 由特性启用的可选依赖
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

# 依赖特性语法
[[dependencies]]
name = "serde"
version = "^1.0"

# 特性可以启用 serde 的 derive 特性
[features]
derive = ["serde/derive"]
```

---

## 构建配置

`[build]` 部分配置构建系统行为。

### 字段

| 字段 | 类型 | 必需 | 描述 |
|------|------|------|------|
| `parallel` | 布尔值 | 否 | 启用并行构建（默认：false）|
| `jobs` | 整数 | 否 | 并行作业数 |
| `symbol_visibility` | 布尔值 | 否 | 符号可见性（默认：false 为隐藏）|
| `submodule_deps` | 表 | 否 | 用于共享链接的子模块内部依赖 |

### 示例

```toml
[build]
parallel = true
jobs = 4
symbol_visibility = false  # 默认隐藏

# 对于具有多个子模块/组件的项目
[build.submodule_deps]
api = ["base"]           # API 依赖于 base
feature = ["base", "core"]  # Feature 依赖于 base 和 core
```

`submodule_deps` 映射到 `CCGO_CONFIG_DEPS_MAP` CMake 变量用于共享库链接。

---

## 平台配置

平台特定配置在 `[platforms.<platform>]` 下定义。

### 支持的平台

- `android`
- `ios`
- `macos`
- `windows`
- `linux`
- `ohos`（OpenHarmony）

### Android 配置

```toml
[platforms.android]
min_sdk = 21                        # 最小 SDK 版本
architectures = [                    # 目标架构
    "armeabi-v7a",
    "arm64-v8a",
    "x86_64"
]
```

### iOS 配置

```toml
[platforms.ios]
min_version = "13.0"  # 最小 iOS 部署目标
```

### macOS 配置

```toml
[platforms.macos]
min_version = "10.15"  # 最小 macOS 部署目标
```

### Windows 配置

```toml
[platforms.windows]
toolchain = "all"   # all、msvc 或 mingw
```

工具链选项：
- `"all"`：使用 MSVC 和 MinGW 构建（默认）
- `"msvc"`：仅 MSVC
- `"mingw"`：仅 MinGW

### Linux 配置

```toml
[platforms.linux]
architectures = ["x86_64", "aarch64"]
```

### OpenHarmony (OHOS) 配置

```toml
[platforms.ohos]
min_api = 9                          # 最小 API 级别
architectures = [
    "armeabi-v7a",
    "arm64-v8a"
]
```

### 完整平台示例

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

## 二进制和示例目标

### 二进制目标

使用 `[[bin]]` 定义可执行二进制文件：

```toml
[[bin]]
name = "my-cli"              # 二进制名称
path = "src/bin/cli.cpp"     # 主源文件路径

[[bin]]
name = "my-server"
path = "src/bin/server.cpp"
```

运行二进制文件：
```bash
ccgo run --bin my-cli
ccgo run --bin my-server -- --help
```

### 应用目标

`ccgo run --app <名称>` 是简单 C++、CMake/ImGui/Qt、Flutter、Tauri 的统一入口，
目录统一为 `app/`：

```toml
[[app]]
name = "basic"
path = "app/basic/main.cpp"
# framework = "cpp"  # 可省略：从源文件或 main.cpp/.cc/.cxx 自动识别
```

```bash
ccgo run --app basic
ccgo run --app basic --release --build-only
```

简单 C++ 应用使用生成的 CMake 项目；完整应用保留自己的构建工程：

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
# platform = "android"  # 只构建时默认选择当前宿主桌面平台
# device = "device-id"  # 桌面默认采用 platform，移动端交给 Flutter 选择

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

`path` 默认是 `app/<名称>` 或单文件 `app/<名称>.cpp`/`.cc`/`.cxx`；没有 `[[app]]` 配置时也可直接发现该目录。
省略 `framework` 时，根据 C++ 源文件、`main.cpp`/`.cc`/`.cxx`、`CMakeLists.txt`、`pubspec.yaml`、
`src-tauri/tauri.conf.json`（也支持 JSON5/Tauri.toml）识别框架；
同时发现多个框架时必须显式选择。

| 框架 | 默认运行 | `--build-only` |
|------|----------|----------------|
| `cpp`（单源文件） | 编译并执行 | 只编译 |
| `cmake`（ImGui/Qt/自定义） | 配置、构建、执行 | 只配置、构建 |
| `flutter` | `flutter run --device-id <设备> --debug` | `flutter build <平台> --debug` |
| `tauri` | `cargo tauri dev` | `cargo tauri build --debug` |

`--release` 将对应工具切换到 release 模式。CMake 使用应用自身的多源文件、依赖和资源配置，
支持 `target`，构建目录为 `target/run/app/<名称>/<debug|release>/`。
默认执行文件名取 `target` 或应用名称（Windows 添加 `.exe`），其他路径可通过
`executable` 指定，例如 `bin/demo` 或 `Demo.app`，相对构建目录或多配置生成器的配置子目录解析。
程序工作目录是应用源码目录，便于读取相对路径资源。

C++/CMake 的 `build_args` 是配置参数，`run_args` 和 `--` 后参数传给应用程序。
Flutter/Tauri 的 `build_args` 用于只构建，`run_args` 用于正常运行，
`--` 后参数追加到对应框架命令。这些字段是参数数组，不是 shell 命令字符串。
应用不使用 ccgo features 参数，请通过框架参数配置。
`--app` 与 `--bin` 互斥。

简单 C++ 应用编译单个入口源文件，可链接 `target/run/lib` 中的项目库；
多源文件工程使用 CMake。`ccgo clean app` 清理 `target/run/app/` 和应用构建缓存。

需要预先安装对应工具链和应用依赖。ccgo 不生成 Flutter/Tauri/Qt 工程，
不自动导入或构建 C++ SDK，也不提供统一的移动端打包流程。
ImGui 和 Qt 使用自己的 CMake 集成；模板附带独立的 ImGui/GLFW/OpenGL 桌面应用。

## 发布配置

### Maven 发布（Android/KMP）

`[publish.android.maven].dependencies` 是 Android 依赖的唯一来源：Gradle
CCGO 插件和 `ccgo publish android` 都从这里读取，不需要再在
`android/gradle/libs.versions.toml` 维护 `commDependencies`。

```toml
[publish.android.maven]
group_id = "com.example.mylib"
artifact_id = "mylib"  # 可选，默认为包名
channel_desc = ""       # 例如 "beta"、"release"

dependencies = [
    "com.example:dep1:1.0.0",
    "com.example:dep2:2.0.0"
]
```

### Apple 发布（CocoaPods/SPM）

```toml
[publish.apple]
pod_name = "MyLib"
platforms = ["ios", "macos"]
min_ios_version = "13.0"
min_macos_version = "10.15"
summary = "我的库描述"

[publish.apple.cocoapods]
enabled = true
repo = "trunk"  # 或 "private" 带 spec_repo URL
license = "MIT"
homepage = "https://github.com/user/mylib"
static_framework = true

[publish.apple.spm]
enabled = true
git_url = "https://github.com/user/mylib"
use_local_path = false
```

### OHOS 发布（OHPM）

`[publish.ohos.ohpm]` 中的包名和依赖由 `ccgo build ohos` / `ccgo publish ohos`
同步到 `ohos/main_ohos_sdk/oh-package.json5`；`file:` 本地 native 库条目会保留。
依赖支持 `{ name, version }` 表、坐标字符串 `"@scope/pkg:^1.0.0"` 或表映射。

```toml
[publish.ohos.ohpm]
name_id = "@example/mylib"
registry = "official"  # official、private 或 local
dependencies = [
    { name = "@example/stdcomm", version = "^0.0.7" },
]
```

---

## 完整示例

### 单包库

```toml
[package]
name = "mylib"
version = "1.0.0"
description = "我的 C++ 库"
authors = ["开发者 <dev@example.com>"]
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

### 多包工作区

**工作区根目录（CCGO.toml）：**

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

# 可选：工作区根也可以是一个包
[package]
name = "myproject"
version = "1.0.0"
```

**成员包（core/CCGO.toml）：**

```toml
[package]
name = "myproject-core"
version = "1.0.0"
description = "核心库"

[[dependencies]]
name = "fmt"
workspace = true  # 从工作区继承

[[dependencies]]
name = "spdlog"
version = "^1.12"
git = "https://github.com/gabime/spdlog.git"
```

**成员包（utils/CCGO.toml）：**

```toml
[package]
name = "myproject-utils"
version = "1.0.0"
description = "实用工具库"

[[dependencies]]
name = "fmt"
workspace = true
features = ["chrono"]  # 向工作区依赖添加额外特性

[[dependencies]]
name = "myproject-core"
path = "../core"  # 依赖于另一个工作区成员
```

### 带二进制和示例的库

```toml
[package]
name = "advanced-lib"
version = "2.0.0"
description = "带 CLI 工具的高级 C++ 库"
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
# 默认为 app/basic.cpp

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

## 版本迁移说明

### 从 Python CLI (v3.0) 到 Rust CLI (v3.1+)

CCGO.toml 格式的主要变化：

1. **部分名称：**
   - `[project]` 现在是 `[package]`（但 `[project]` 仍作为别名工作）

2. **新特性：**
   - 用于多包项目的 `[workspace]` 部分
   - 用于条件编译的 `[features]` 部分
   - 用于可执行文件的 `[[bin]]` 和 `[[app]]` 部分
   - 用于依赖继承的 `workspace = true`
   - 工作区配置中的 `resolver` 字段

3. **依赖项：**
   - 从字典格式更改为表数组（`[[dependencies]]`）
   - 添加了对工作区依赖继承的支持
   - 添加了 `optional`、`features`、`default_features` 字段

4. **平台配置：**
   - 移至 `[platforms.<name>]` 部分
   - 简化字段名称（例如 `min_sdk` 而不是 Android 特定名称）

5. **构建配置：**
   - 新增 `[build]` 部分
   - 添加了 `parallel`、`jobs`、`submodule_deps` 字段

---

## 最佳实践

1. **版本控制**：始终将 `CCGO.toml` 提交到版本控制
2. **语义化版本**：使用正确的 semver（MAJOR.MINOR.PATCH）
3. **包名称**：使用不带空格的小写名称（推荐 kebab-case）
4. **工作区组织**：
   - 对相关包使用工作区
   - 在工作区根目录定义共享依赖
   - 使用 `resolver = "2"` 以获得更好的依赖解析
5. **特性**：
   - 保持 `default` 特性最小化
   - 使用特性使依赖可选
   - 在 README 中记录特性
6. **平台支持**：仅配置实际支持的平台
7. **依赖项**：
   - 在生产中固定版本（git 依赖使用 `tag` 或 `rev`）
   - 在开发中使用 `^` 版本范围以获得灵活性
   - 使用锁文件（`CCGO.toml.lock`）进行可重现构建

---

## 验证

CCGO 在解析时验证 `CCGO.toml`。常见错误：

| 错误 | 原因 | 解决方案 |
|------|------|----------|
| "must contain either [package] or [workspace]" | 缺少两个部分 | 至少添加一个部分 |
| "Invalid version requirement" | semver 语法错误 | 修复版本字符串（例如 "^1.0.0"）|
| "Unknown feature" | 请求未定义的特性 | 检查 `[features]` 部分 |
| "workspace dependency not found" | `workspace = true` 但不在工作区依赖中 | 添加到 `[[workspace.dependencies]]` |
| "Failed to parse CCGO.toml" | TOML 语法错误 | 检查 TOML 语法 |

---

## 另请参阅

- [CLI 参考](cli.zh.md) - CCGO 命令行界面
- [快速入门](../getting-started/quickstart.zh.md) - 快速入门指南
- [项目结构](../getting-started/project-structure.zh.md) - 项目组织结构
- [依赖管理](../features/dependency-management.zh.md) - 管理依赖

## 按源码目录配置编译选项

使用 `directory_options` 为指定目录的 C/C++ 源文件追加编译选项，适合第三方代码和历史代码的 warning 豁免。启用此功能需要 CMake 3.19 或更高版本。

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

- `path` 是相对于 `CCGO.toml` 项目根目录的已有目录，不能使用绝对路径、`..` 或 glob。
- `recursive` 默认 `true`；设为 `false` 时只匹配该目录直接包含的源文件。
- `c_flags` 只应用于 C，`cpp_flags` 只应用于 C++。每个数组元素是一项编译参数，支持包含空格，不接受分号、`>` 或 CMake generator expression。
- 所有匹配规则按声明顺序追加，不影响其他目录。`src/foo` 不会匹配 `src/foobar`。选项通过 source 属性应用，覆盖跨 CMake 子目录使用同一源文件的情况，也适用于 upstream CMake 适配构建。
- 合并顺序是全局 build、全局 profile、平台 build、平台 profile。Profile 支持 `[profile.NAME.cmake]` 和 `[profile.NAME.platforms.ios.build.cmake]` 下的同名数组；profile 继承遵循现有 `merge = "replace" / "extend"` 规则。

建议优先使用 `-Wno-error=xxx` 保留诊断；`-Wno-xxx` 会完全关闭对应 warning。选项依赖编译器，请用平台规则区分 Clang/GCC 与 MSVC。

匹配的是编译单元的源码路径。若业务目录的 `.cpp` 包含第三方 `writer.h`，只配置头文件所在目录不会豁免该编译单元，需要配置包含它的源码目录。由 generator expression 指定的 target source 暂不参与目录匹配。

规则在 configure 结束时应用；修改或删除规则后运行 `ccgo build` 重新 configure 即可，无需手动清理构建目录。此功能通过 `CMAKE_PROJECT_INCLUDE` 接入，并保留通过 CMake `-D` 参数显式传入的其他 project include。

## 自定义链接库、选项和 Apple frameworks

通过原生字段设置最终 SDK target 的链接依赖，不需要修改全局 CMake 模板或编写注入脚本：

```toml
[platforms.ios.build.cmake]
link_libraries = ["resolv", "z"]
frameworks = ["Security", "SystemConfiguration"]
link_options = ["LINKER:-dead_strip"]
```

| 字段 | 内容 | 生效范围 |
| --- | --- | --- |
| `link_libraries` | 系统库名、已有 CMake target 名或库文件绝对路径 | 最终 SDK target |
| `link_options` | 每个元素是一项链接选项，支持 CMake `LINKER:` / `SHELL:` 和 generator expression | 动态库直接应用；静态库通过 interface 传给同一 CMake 构建中的消费者 |
| `frameworks` | Apple framework 名，不带 `-framework` 前缀 | Apple 最终 SDK target；其他平台报错 |

也可以放在 `[build.cmake]`、`[profile.NAME.cmake]` 或 `[profile.NAME.platforms.ios.build.cmake]`。合并顺序为全局 build、全局 profile、平台 build、平台 profile；profile 继承仍遵循 `merge = "replace" / "extend"`。所有列表按顺序追加，每项必须非空且不能包含分号。选项是否可用取决于目标平台和链接器。

启用此功能需要 CMake 3.19+。设置在 configure 结束时追加到 target 的 `LINK_LIBRARIES` / `LINK_OPTIONS` 属性，不依赖 `CMAKE_SHARED_LINKER_FLAGS` 等全局变量，因此不受 iOS 工具链覆盖这些变量的影响，也不会把设置加到其他模块子库。与目录级编译选项共用 project hook，并保留显式传入的其他 `CMAKE_PROJECT_INCLUDE` 脚本。

常规模板作用于最终静态/动态 SDK target；upstream 适配作用于 `build.cmake.target` 指定的 target（支持 alias）。自定义根 CMake 项目需要使用与项目同名或 `<项目名>_static` 的 target，或提供 `STATIC_TARGET` / `SHARED_TARGET` 变量；没有匹配的 target 会报错。

静态库通过 interface 声明这些依赖，但不会将系统库或额外归档自动打包进 `.a`。独立分发 SDK ZIP / XCFramework 时，这些设置不会自动写入 CocoaPods、SPM 等发布元数据；外部消费者仍需声明相应链接依赖。修改或删除配置后重新运行 `ccgo build` 即可。

也兼容使用者直接填写标准 `CMAKE_SHARED_LINKER_FLAGS`，无需改用 ccgo 专用变量：

```toml
[platforms.ios.build.cmake]
arguments = ["-DCMAKE_SHARED_LINKER_FLAGS:STRING=-lresolv"]
```

ccgo 在工具链执行前保存本次 configure 命令中的标准变量值，内部通过 `CCGO_CMAKE_SHARED_LINKER_FLAGS` 传给 configure 结束时的处理。如果目标所在目录的全局 linker flags 或 target 的 `LINK_FLAGS` 已保留整段原值，则不重复添加；否则追加到最终 shared SDK target 的 `LINK_FLAGS`。因此 iOS/tvOS/watchOS 工具链的普通 `set()` 覆盖不会丢掉该配置。支持 `-DNAME=value`、`-DNAME:STRING=value` 和分开的 `"-D", "NAME=value"` 参数形式，重复定义以最后一项为准，带引号的参数保持原样。

这个兼容机制只补偿 `CMAKE_SHARED_LINKER_FLAGS`，不把它应用于静态库或可执行程序。标准变量原有的全局作用域仍然保留：未覆盖它的工具链会把它应用到其他 shared target；需要严格限制到最终 SDK target 时使用原生 `link_libraries` / `link_options`。其他任意 `-D` 变量仍遵循 CMake 和工具链本身的行为。

复杂自定义仍可通过 `[platforms.ios.build]` 的 `cmake_file` 注入脚本；注意该字段与 `cmake` 同级，并不位于 `[platforms.ios.build.cmake]` 内。显式配置 `cmake_file` 会关闭根 `CCGO.cmake` 的自动发现；若需要两者，另在 `[build]` 中显式设置 `cmake_file = "CCGO.cmake"`。
