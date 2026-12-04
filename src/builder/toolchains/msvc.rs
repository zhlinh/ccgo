//! MSVC toolchain detection for Windows
//!
//! Detects and configures Microsoft Visual C++ for Windows builds.
//! Note: Native MSVC builds are only available on Windows.

use std::path::PathBuf;
#[cfg(target_os = "windows")]
use std::process::Command;

use anyhow::{bail, Result};

use super::Toolchain;

#[cfg(any(target_os = "windows", test))]
fn installed_toolset(root: &std::path::Path, toolset: &str) -> bool {
    std::fs::read_dir(root.join("VC/Tools/MSVC")).is_ok_and(|entries| {
        entries.flatten().any(|entry| {
            let version = entry.file_name().to_string_lossy().to_string();
            let matches = match toolset {
                "v141" => version.starts_with("14.1"),
                "v142" => version.starts_with("14.2"),
                "v143" => version.starts_with("14.3") || version.starts_with("14.4"),
                "v145" => version.starts_with("14.5"),
                _ => false,
            };
            matches && entry.path().join("bin").is_dir()
        })
    })
}

/// MSVC toolchain for Windows builds
pub struct MsvcToolchain {
    /// Visual Studio installation path
    vs_path: PathBuf,
    /// MSVC version
    version: String,
    /// VC tools version (e.g., 14.29.30133)
    vc_tools_version: String,
    /// Target architecture ("x86_64", "aarch64")
    architecture: String,
}

impl MsvcToolchain {
    /// Detect MSVC installation using vswhere (Windows) or xwin (Linux/Docker)
    ///
    /// On Windows: Uses native Visual Studio installation
    /// On Linux: Checks for xwin + clang-cl setup (Docker environment)
    pub fn detect() -> Result<Self> {
        #[cfg(target_os = "windows")]
        {
            Self::detect_windows(None)
        }

        #[cfg(not(target_os = "windows"))]
        {
            Self::detect_xwin()
        }
    }

    /// Detect xwin-based MSVC setup (Linux/Docker with clang-cl)
    #[cfg(not(target_os = "windows"))]
    fn detect_xwin() -> Result<Self> {
        // Check for xwin SDK directory
        let xwin_sdk_path = PathBuf::from("/opt/xwin/sdk");
        if !xwin_sdk_path.exists() {
            bail!(
                "xwin Windows SDK not found at /opt/xwin/sdk\n\
                 For Docker builds with MSVC toolchain, use: --docker --toolchain msvc\n\
                 For cross-compilation, use MinGW instead: --toolchain mingw"
            );
        }

        // Check for clang-cl wrapper script
        let clang_cl_path = PathBuf::from("/usr/local/bin/clang-cl");
        if !clang_cl_path.exists() {
            bail!(
                "clang-cl wrapper not found at /usr/local/bin/clang-cl\n\
                 Your Docker image may be outdated. Please rebuild it:\n\
                 docker rmi ccgo-builder-windows-msvc"
            );
        }

        // Verify LLVM/Clang is available
        let clang_output = std::process::Command::new("clang")
            .arg("--version")
            .output();

        if clang_output.is_err() {
            bail!("clang not found. xwin requires LLVM/Clang to be installed.");
        }

        // Get LLVM/Clang version
        let version = if let Ok(output) = clang_output {
            String::from_utf8_lossy(&output.stdout)
                .lines()
                .next()
                .unwrap_or("unknown")
                .to_string()
        } else {
            "unknown".to_string()
        };

        Ok(Self {
            vs_path: xwin_sdk_path,
            version,
            vc_tools_version: "xwin".to_string(),
            architecture: "x86_64".to_string(),
        })
    }

    #[cfg(target_os = "windows")]
    fn detect_windows(toolset: Option<&str>) -> Result<Self> {
        // Try to find vswhere
        let vswhere_paths = [
            r"C:\Program Files (x86)\Microsoft Visual Studio\Installer\vswhere.exe",
            r"C:\Program Files\Microsoft Visual Studio\Installer\vswhere.exe",
        ];

        let vswhere_path = vswhere_paths
            .iter()
            .find(|p| std::path::Path::new(p).exists())
            .ok_or_else(|| {
                anyhow::anyhow!(
                    "Visual Studio not found. Please install Visual Studio 2019 or later."
                )
            })?;

        // Read path and version from the same installation, and consider older
        // installations when the newest one lacks the requested toolset.
        let output = Command::new(vswhere_path)
            .args([
                "-all",
                "-products",
                "*",
                "-requires",
                "Microsoft.VisualStudio.Component.VC.Tools.x86.x64",
                "-format",
                "json",
                "-utf8",
            ])
            .output()
            .map_err(|e| anyhow::anyhow!("Failed to run vswhere: {}", e))?;
        anyhow::ensure!(
            output.status.success(),
            "vswhere failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let installations: Vec<serde_json::Value> = serde_json::from_slice(&output.stdout)?;
        let installation = installations.iter().find(|item| {
            let Some(path) = item["installationPath"].as_str() else { return false; };
            toolset.map_or(true, |requested| installed_toolset(&PathBuf::from(path), requested))
        }).ok_or_else(|| anyhow::anyhow!(
            "No Visual Studio installation with {} found. Install the requested MSVC toolset using Visual Studio Installer.",
            toolset.unwrap_or("C++ tools")))?;
        let vs_path = PathBuf::from(installation["installationPath"].as_str().unwrap());
        let version = installation["installationVersion"]
            .as_str()
            .unwrap_or("16")
            .to_string();

        // Get VC tools version
        let vc_version_file = vs_path
            .join("VC")
            .join("Auxiliary")
            .join("Build")
            .join("Microsoft.VCToolsVersion.default.txt");

        let vc_tools_version = if vc_version_file.exists() {
            std::fs::read_to_string(&vc_version_file)
                .unwrap_or_default()
                .trim()
                .to_string()
        } else {
            "unknown".to_string()
        };

        Ok(Self {
            vs_path,
            version,
            vc_tools_version,
            architecture: "x86_64".to_string(),
        })
    }

    /// Get the Visual Studio installation path
    pub fn vs_path(&self) -> &PathBuf {
        &self.vs_path
    }

    /// Get the Visual Studio version
    pub fn version(&self) -> &str {
        &self.version
    }

    /// Get the VC tools version
    pub fn vc_tools_version(&self) -> &str {
        &self.vc_tools_version
    }

    /// Get the path to vcvarsall.bat
    pub fn vcvarsall_path(&self) -> PathBuf {
        self.vs_path
            .join("VC")
            .join("Auxiliary")
            .join("Build")
            .join("vcvarsall.bat")
    }

    /// Get CMake generator for this MSVC version
    pub fn cmake_generator(&self) -> &str {
        // xwin environment (Linux + clang-cl) uses Ninja
        if self.vc_tools_version == "xwin" {
            return "Ninja";
        }

        // Native Windows MSVC uses Visual Studio generator
        // Parse major version to determine generator
        let major = self
            .version
            .split('.')
            .next()
            .and_then(|v| v.parse::<u32>().ok())
            .unwrap_or(16);

        match major {
            18 => "Visual Studio 18 2026",
            17 => "Visual Studio 17 2022",
            16 => "Visual Studio 16 2019",
            15 => "Visual Studio 15 2017",
            _ => "Visual Studio 16 2019", // Default to VS 2019
        }
    }

    /// Detect MSVC for a specific target architecture.
    ///
    /// xwin (Docker) stays x64-only; on native Windows the CMake generator platform
    /// is set to `x64` (x86_64) or `ARM64` (aarch64).
    pub fn detect_for_arch(arch: &str) -> Result<Self> {
        let mut tc = Self::detect()?;
        tc.architecture = arch.to_string();
        Ok(tc)
    }

    pub fn detect_for_config(
        arch: &str,
        config: &crate::config::WindowsMsvcConfig,
    ) -> Result<Self> {
        config.validate()?;
        #[cfg(target_os = "windows")]
        {
            let mut tc = Self::detect_windows(Some(&config.toolset))?;
            tc.architecture = arch.to_string();
            Ok(tc)
        }
        #[cfg(not(target_os = "windows"))]
        {
            let _ = arch;
            bail!("MSVC toolset {} requires native Windows with Visual Studio. Docker/xwin uses Clang and cannot guarantee this toolset; use --toolchain mingw for cross-compilation.", config.toolset);
        }
    }

    /// Get the target architecture string
    pub fn architecture(&self) -> &str {
        &self.architecture
    }

    /// Map architecture string to `CMAKE_GENERATOR_PLATFORM` value
    fn cmake_generator_platform(&self) -> &str {
        match self.architecture.as_str() {
            "aarch64" | "arm64" => "ARM64",
            "x86" | "i686" | "i386" => "Win32",
            "arm" | "armv7" => "ARM",
            _ => "x64",
        }
    }

    /// Check if this is an xwin-based setup (Linux + clang-cl)
    pub fn is_xwin(&self) -> bool {
        self.vc_tools_version == "xwin"
    }
}

impl Toolchain for MsvcToolchain {
    fn name(&self) -> &str {
        "msvc"
    }

    fn is_available(&self) -> bool {
        self.vs_path.exists() && self.vcvarsall_path().exists()
    }

    fn path(&self) -> Option<PathBuf> {
        Some(self.vs_path.clone())
    }

    fn cmake_variables(&self) -> Vec<(String, String)> {
        let mut vars = vec![(
            "CMAKE_GENERATOR".to_string(),
            self.cmake_generator().to_string(),
        )];

        // Native Windows MSVC needs platform specification
        if !self.is_xwin() {
            vars.push((
                "CMAKE_GENERATOR_PLATFORM".to_string(),
                self.cmake_generator_platform().to_string(),
            ));
        } else {
            // xwin environment uses a CMake toolchain file extracted to ~/.ccgo/cmake/
            // by the embedded cmake_templates system (same as ios/tvos/watchos toolchains)
            let home = std::env::var("HOME")
                .or_else(|_| std::env::var("USERPROFILE"))
                .unwrap_or_default();
            let toolchain_path =
                PathBuf::from(home).join(".ccgo/cmake/windows-msvc.toolchain.cmake");
            vars.push((
                "CMAKE_TOOLCHAIN_FILE".to_string(),
                toolchain_path.display().to_string(),
            ));
            // Pass target arch so the toolchain file can select the correct
            // xwin SDK lib path (crt/lib/x86_64 vs crt/lib/aarch64) and
            // Clang target triple (x86_64-pc-windows-msvc vs aarch64-pc-windows-msvc).
            vars.push(("CCGO_XWIN_ARCH".to_string(), self.architecture.clone()));
        }

        vars
    }

    fn validate(&self) -> Result<()> {
        if !self.vs_path.exists() {
            if self.is_xwin() {
                bail!(
                    "xwin Windows SDK not found at: {}\n\
                     Your Docker image may be missing xwin installation.",
                    self.vs_path.display()
                );
            } else {
                bail!(
                    "Visual Studio installation not found at: {}",
                    self.vs_path.display()
                );
            }
        }

        // For native Windows, check vcvarsall.bat
        if !self.is_xwin() {
            let vcvarsall = self.vcvarsall_path();
            if !vcvarsall.exists() {
                bail!("vcvarsall.bat not found at: {}", vcvarsall.display());
            }
        } else {
            // For xwin, check clang-cl
            let clang_cl = PathBuf::from("/usr/local/bin/clang-cl");
            if !clang_cl.exists() {
                bail!(
                    "clang-cl wrapper not found at: {}\n\
                     Your Docker image may be outdated.",
                    clang_cl.display()
                );
            }
        }

        Ok(())
    }
}

/// Check if MSVC is available
pub fn is_msvc_available() -> bool {
    MsvcToolchain::detect().is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generator_platform_matches_the_requested_architecture() {
        let mut toolchain = MsvcToolchain {
            vs_path: PathBuf::new(),
            version: "17.0".into(),
            vc_tools_version: "14.29.30133".into(),
            architecture: String::new(),
        };
        for (arch, platform) in [
            ("x86", "Win32"),
            ("i686", "Win32"),
            ("x86_64", "x64"),
            ("aarch64", "ARM64"),
        ] {
            toolchain.architecture = arch.into();
            assert_eq!(toolchain.cmake_generator_platform(), platform);
        }
    }

    #[test]
    fn detects_side_by_side_toolsets() {
        let temp = tempfile::tempdir().unwrap();
        for version in ["14.29.30133", "14.40.33807"] {
            std::fs::create_dir_all(temp.path().join("VC/Tools/MSVC").join(version).join("bin"))
                .unwrap();
        }
        assert!(installed_toolset(temp.path(), "v142"));
        assert!(installed_toolset(temp.path(), "v143"));
        assert!(!installed_toolset(temp.path(), "v141"));
    }

    #[cfg(not(target_os = "windows"))]
    #[test]
    fn xwin_cannot_claim_native_toolset() {
        let result = MsvcToolchain::detect_for_config(
            "x86_64",
            &crate::config::WindowsMsvcConfig::default(),
        );
        assert!(result
            .err()
            .unwrap()
            .to_string()
            .contains("requires native Windows"));
    }
}
