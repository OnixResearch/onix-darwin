// SPDX-License-Identifier: Apache-2.0
//! Project inspection, iOS Simulator SDK / RuntimeRoot discovery, local toolchain
//! detection, clean-room `libSystem.B.tbd` synthesis, Info.plist bundle assembly,
//! and remote Mac SSH `xcodebuild` command generation.

use crate::error::{
    CatalogError, DEFAULT_IOS_VERSION, abs_path, glob_paths, home_dir, rel_path_str, resolve_tool,
    sanitize_swift_ident, shell_join,
};
use crate::macho::{plist_str, read_plist_dict, write_plist_dict};
use regex::Regex;
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

pub const IGNORED_PROJECT_DIRS: &[&str] = &[
    ".git",
    ".build",
    ".onix-build",
    ".swiftpm",
    "build",
    "DerivedData",
    "__pycache__",
    "node_modules",
];

pub const CLEANROOM_LIBSYSTEM_TBD_SYMBOLS: &[&str] = &[
    "___bzero",
    "___error",
    "___memcpy_chk",
    "___memset_chk",
    "___snprintf_chk",
    "___stack_chk_fail",
    "___stack_chk_guard",
    "__exit",
    "_abort",
    "_accept",
    "_atoi",
    "_atol",
    "_bind",
    "_bzero",
    "_calloc",
    "_ceil",
    "_clock_gettime",
    "_close",
    "_connect",
    "_cos",
    "_cosf",
    "_dlclose",
    "_dlerror",
    "_dlopen",
    "_dlsym",
    "_dprintf",
    "_dup",
    "_dup2",
    "_exit",
    "_fabs",
    "_fcntl",
    "_fflush",
    "_floor",
    "_fprintf",
    "_free",
    "_fstat",
    "_fsync",
    "_ftruncate",
    "_getenv",
    "_geteuid",
    "_getpid",
    "_getppid",
    "_getsockopt",
    "_gettimeofday",
    "_getuid",
    "_ioctl",
    "_isatty",
    "_listen",
    "_lseek",
    "_malloc",
    "_memchr",
    "_memcmp",
    "_memcpy",
    "_memmove",
    "_memset",
    "_mmap",
    "_mprotect",
    "_munmap",
    "_nanosleep",
    "_open",
    "_perror",
    "_pipe",
    "_poll",
    "_posix_memalign",
    "_pread",
    "_printf",
    "_pthread_cond_broadcast",
    "_pthread_cond_destroy",
    "_pthread_cond_init",
    "_pthread_cond_signal",
    "_pthread_cond_wait",
    "_pthread_create",
    "_pthread_detach",
    "_pthread_join",
    "_pthread_mutex_destroy",
    "_pthread_mutex_init",
    "_pthread_mutex_lock",
    "_pthread_mutex_unlock",
    "_putchar",
    "_puts",
    "_pwrite",
    "_read",
    "_realloc",
    "_recv",
    "_recvfrom",
    "_recvmsg",
    "_select",
    "_send",
    "_sendmsg",
    "_sendto",
    "_setsockopt",
    "_shutdown",
    "_sin",
    "_sinf",
    "_sleep",
    "_snprintf",
    "_socket",
    "_socketpair",
    "_sqrt",
    "_sqrtf",
    "_stat",
    "_strchr",
    "_strcmp",
    "_strcpy",
    "_strdup",
    "_strerror",
    "_strlen",
    "_strncmp",
    "_strncpy",
    "_strnlen",
    "_strrchr",
    "_strstr",
    "_strtol",
    "_strtoll",
    "_strtoul",
    "_strtoull",
    "_time",
    "_unlink",
    "_usleep",
    "_vsnprintf",
    "_write",
];

pub fn render_cleanroom_libsystem_tbd(symbols: &[&str]) -> String {
    let mut out = String::from(
        "--- !tapi-tbd\n\
         tbd-version:           4\n\
         targets:               [ arm64-ios-simulator ]\n\
         install-name:          '/usr/lib/libSystem.B.dylib'\n\
         current-version:       1345.100.2\n\
         compatibility-version: 1.0.0\n\
         exports:\n\
         \x20 - targets:           [ arm64-ios-simulator ]\n\
         \x20   symbols:\n",
    );
    for sym in symbols {
        out.push_str("      - ");
        out.push_str(sym);
        out.push('\n');
    }
    out.push_str("...\n");
    out
}

#[derive(Debug, Clone)]
pub struct ProjectInfo {
    pub dir: PathBuf,
    pub name: String,
    pub bundle_id: String,
    pub scheme: String,
    pub ios_version: String,
    pub target_triple: String,
    pub language: String,
    pub info_plist: Option<PathBuf>,
    pub info_plist_data: plist::Dictionary,
    pub package_swift: Option<PathBuf>,
    pub xcodeproj: Option<PathBuf>,
    pub xcworkspace: Option<PathBuf>,
    pub icon: Option<PathBuf>,
    pub swift_sources: Vec<PathBuf>,
    pub objc_sources: Vec<PathBuf>,
    pub c_sources: Vec<PathBuf>,
    pub headers: Vec<PathBuf>,
    pub include_dirs: Vec<PathBuf>,
}

impl ProjectInfo {
    pub fn to_json(&self) -> Value {
        let mut all_sources: Vec<String> = Vec::new();
        let mut rel_all: Vec<String> = Vec::new();
        for p in self
            .swift_sources
            .iter()
            .chain(self.objc_sources.iter())
            .chain(self.c_sources.iter())
        {
            all_sources.push(p.to_string_lossy().into_owned());
            rel_all.push(rel_path_str(p, &self.dir));
        }

        json!({
            "dir": self.dir.to_string_lossy(),
            "name": self.name,
            "bundle_id": self.bundle_id,
            "scheme": self.scheme,
            "ios_version": self.ios_version,
            "language": self.language,
            "info_plist": self.info_plist.as_ref().map(|p| p.to_string_lossy().into_owned()),
            "package_swift": self.package_swift.as_ref().map(|p| p.to_string_lossy().into_owned()),
            "xcodeproj": self.xcodeproj.as_ref().map(|p| p.to_string_lossy().into_owned()),
            "xcworkspace": self.xcworkspace.as_ref().map(|p| p.to_string_lossy().into_owned()),
            "icon": self.icon.as_ref().map(|p| p.to_string_lossy().into_owned()),
            "sources": {
                "swift": self.swift_sources.iter().map(|p| p.to_string_lossy().into_owned()).collect::<Vec<_>>(),
                "objc": self.objc_sources.iter().map(|p| p.to_string_lossy().into_owned()).collect::<Vec<_>>(),
                "c": self.c_sources.iter().map(|p| p.to_string_lossy().into_owned()).collect::<Vec<_>>(),
                "headers": self.headers.iter().map(|p| p.to_string_lossy().into_owned()).collect::<Vec<_>>(),
                "all": all_sources,
                "rel_all": rel_all,
            },
            "include_dirs": self.include_dirs.iter().map(|p| p.to_string_lossy().into_owned()).collect::<Vec<_>>(),
        })
    }
}

fn parse_package_swift_name(path: &Path) -> Option<String> {
    static RE_PKG_NAME: OnceLock<Regex> = OnceLock::new();
    let re = RE_PKG_NAME
        .get_or_init(|| Regex::new(r#"\bname\s*:\s*"([^"]+)""#).expect("valid package name regex"));
    let txt = fs::read_to_string(path).ok()?;
    re.captures(&txt).map(|c| c[1].trim().to_string())
}

struct WalkCollector {
    package_swift: PathBuf,
    swift_sources: Vec<PathBuf>,
    objc_sources: Vec<PathBuf>,
    c_sources: Vec<PathBuf>,
    headers: Vec<PathBuf>,
    include_dirs: BTreeSet<PathBuf>,
    info_plist_candidates: Vec<PathBuf>,
    xcodeproj: Option<PathBuf>,
    xcworkspace: Option<PathBuf>,
    png_candidates: Vec<PathBuf>,
}

fn walk_project_dir(dir: &Path, col: &mut WalkCollector) {
    let Ok(rd) = fs::read_dir(dir) else {
        return;
    };
    let mut dirs: Vec<(String, PathBuf)> = Vec::new();
    let mut files: Vec<(String, PathBuf)> = Vec::new();
    for entry in rd.flatten() {
        let p = entry.path();
        let name = entry.file_name().to_string_lossy().into_owned();
        if p.is_dir() {
            dirs.push((name, p));
        } else {
            files.push((name, p));
        }
    }
    dirs.sort_by(|a, b| a.0.cmp(&b.0));
    files.sort_by(|a, b| a.0.cmp(&b.0));

    for (fn_name, full) in files {
        let low = fn_name.to_ascii_lowercase();
        if fn_name == "Info.plist" {
            col.info_plist_candidates.push(full);
        } else if low.ends_with(".swift") {
            if abs_path(&full) != abs_path(&col.package_swift) {
                col.swift_sources.push(full);
            }
        } else if low.ends_with(".m") || low.ends_with(".mm") {
            col.objc_sources.push(full);
        } else if low.ends_with(".c")
            || low.ends_with(".cc")
            || low.ends_with(".cpp")
            || low.ends_with(".cxx")
        {
            col.c_sources.push(full);
        } else if low.ends_with(".h") || low.ends_with(".hpp") {
            col.headers.push(full);
            col.include_dirs.insert(dir.to_path_buf());
        } else if low.ends_with(".png") {
            col.png_candidates.push(full);
        }
    }

    for (d_name, full) in dirs {
        if IGNORED_PROJECT_DIRS.contains(&d_name.as_str()) || d_name.ends_with(".app") {
            continue;
        }
        if d_name.ends_with(".xcworkspace") {
            if col.xcworkspace.is_none() {
                col.xcworkspace = Some(full);
            }
            continue;
        }
        if d_name.ends_with(".xcodeproj") {
            if col.xcodeproj.is_none() {
                col.xcodeproj = Some(full);
            }
            continue;
        }
        walk_project_dir(&full, col);
    }
}

pub fn inspect_ios_project(
    project_dir: &str,
    name: Option<&str>,
    bundle_id: Option<&str>,
    scheme: Option<&str>,
    ios_version: Option<&str>,
) -> Result<ProjectInfo, CatalogError> {
    let proj_abs = abs_path(project_dir);
    if !proj_abs.is_dir() {
        return Err(CatalogError::new(
            format!("Project directory not found: {}", proj_abs.display()),
            2,
        ));
    }

    let package_swift = proj_abs.join("Package.swift");
    let has_package_swift = package_swift.is_file();

    let mut col = WalkCollector {
        package_swift: package_swift.clone(),
        swift_sources: Vec::new(),
        objc_sources: Vec::new(),
        c_sources: Vec::new(),
        headers: Vec::new(),
        include_dirs: BTreeSet::new(),
        info_plist_candidates: Vec::new(),
        xcodeproj: None,
        xcworkspace: None,
        png_candidates: Vec::new(),
    };
    walk_project_dir(&proj_abs, &mut col);

    let mut info_plist_path: Option<PathBuf> = None;
    let mut plist_data = plist::Dictionary::new();
    if !col.info_plist_candidates.is_empty() {
        col.info_plist_candidates.sort_by(|a, b| {
            let da = rel_path_str(a, &proj_abs).split('/').count();
            let db = rel_path_str(b, &proj_abs).split('/').count();
            da.cmp(&db).then_with(|| a.cmp(b))
        });
        let first = col.info_plist_candidates[0].clone();
        plist_data = read_plist_dict(&first).map_err(|e| {
            CatalogError::new(
                format!(
                    "Failed to parse project Info.plist '{}': {}",
                    first.display(),
                    e.message
                ),
                2,
            )
        })?;
        info_plist_path = Some(first);
    }

    let pkg_name = if has_package_swift {
        parse_package_swift_name(&package_swift)
    } else {
        None
    };

    let plist_exec = plist_str(&plist_data, "CFBundleExecutable");
    let plist_name = plist_str(&plist_data, "CFBundleName");
    let dir_base = proj_abs
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "App".to_string());

    let raw_name = name
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from)
        .or_else(|| {
            let t = plist_exec.trim();
            if !t.is_empty() {
                Some(t.to_string())
            } else {
                None
            }
        })
        .or_else(|| {
            let t = plist_name.trim();
            if !t.is_empty() {
                Some(t.to_string())
            } else {
                None
            }
        })
        .or(pkg_name)
        .unwrap_or(dir_base);

    let app_name = sanitize_swift_ident(&raw_name);

    let plist_bid = plist_str(&plist_data, "CFBundleIdentifier");
    let resolved_bundle_id = bundle_id
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from)
        .or_else(|| {
            let t = plist_bid.trim();
            if !t.is_empty() {
                Some(t.to_string())
            } else {
                None
            }
        })
        .unwrap_or_else(|| format!("dev.onixos.{}", app_name.to_ascii_lowercase()));

    let resolved_scheme = scheme
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from)
        .unwrap_or_else(|| app_name.clone());

    let plist_min_os = plist_str(&plist_data, "MinimumOSVersion");
    let resolved_ios_ver = ios_version
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from)
        .or_else(|| {
            let t = plist_min_os.trim();
            if !t.is_empty() {
                Some(t.to_string())
            } else {
                None
            }
        })
        .unwrap_or_else(|| DEFAULT_IOS_VERSION.to_string());

    let target_triple = format!("arm64-apple-ios{resolved_ios_ver}-simulator");

    // Discover optional PNG icon
    let mut icon_path: Option<PathBuf> = None;
    let plist_icon = plist_str(&plist_data, "CFBundleIconFile");
    let plist_icon = plist_icon.trim();
    if !plist_icon.is_empty() {
        let icon_names: Vec<String> = if plist_icon.to_ascii_lowercase().ends_with(".png") {
            vec![plist_icon.to_string()]
        } else {
            vec![format!("{plist_icon}.png"), plist_icon.to_string()]
        };
        for cand in &col.png_candidates {
            if let Some(bn) = cand.file_name().and_then(|s| s.to_str())
                && icon_names.iter().any(|n| n == bn)
            {
                icon_path = Some(cand.clone());
                break;
            }
        }
    }
    if icon_path.is_none() {
        let app_png = format!("{}.png", app_name.to_ascii_lowercase());
        for cand in &col.png_candidates {
            if let Some(bn) = cand.file_name().and_then(|s| s.to_str()) {
                let low = bn.to_ascii_lowercase();
                if low == "appicon.png" || low == "icon.png" || low == app_png {
                    icon_path = Some(cand.clone());
                    break;
                }
            }
        }
    }

    let has_swift = !col.swift_sources.is_empty();
    let has_objc = !col.objc_sources.is_empty();
    let has_c = !col.c_sources.is_empty();
    let lang_count = usize::from(has_swift) + usize::from(has_objc) + usize::from(has_c);
    let language = if lang_count > 1 {
        "mixed"
    } else if has_swift {
        "swift"
    } else if has_objc {
        "objc"
    } else if has_c {
        "c"
    } else {
        "none"
    }
    .to_string();

    Ok(ProjectInfo {
        dir: proj_abs,
        name: app_name,
        bundle_id: resolved_bundle_id,
        scheme: resolved_scheme,
        ios_version: resolved_ios_ver,
        target_triple,
        language,
        info_plist: info_plist_path,
        info_plist_data: plist_data,
        package_swift: if has_package_swift {
            Some(package_swift)
        } else {
            None
        },
        xcodeproj: col.xcodeproj,
        xcworkspace: col.xcworkspace,
        icon: icon_path,
        swift_sources: col.swift_sources,
        objc_sources: col.objc_sources,
        c_sources: col.c_sources,
        headers: col.headers,
        include_dirs: col.include_dirs.into_iter().collect(),
    })
}

#[derive(Debug, Clone)]
pub struct SdkInfo {
    pub found: bool,
    pub path: Option<String>,
    pub source: String,
    pub searched_paths: Vec<String>,
    pub has_headers: bool,
    pub has_libs: bool,
    pub has_frameworks: bool,
}

impl SdkInfo {
    fn inspect_dir(path: &Path, source: &str, searched: Vec<String>) -> Self {
        let abs_p = abs_path(path);
        Self {
            found: true,
            path: Some(abs_p.to_string_lossy().into_owned()),
            source: source.to_string(),
            searched_paths: searched,
            has_headers: abs_p.join("usr").join("include").is_dir(),
            has_libs: abs_p.join("usr").join("lib").is_dir(),
            has_frameworks: abs_p
                .join("System")
                .join("Library")
                .join("Frameworks")
                .is_dir(),
        }
    }

    pub fn to_json(&self) -> Value {
        json!({
            "found": self.found,
            "path": self.path,
            "source": self.source,
            "searched_paths": self.searched_paths,
            "has_headers": self.has_headers,
            "has_libs": self.has_libs,
            "has_frameworks": self.has_frameworks,
        })
    }
}

pub fn discover_ios_sdk(explicit_sdk: Option<&str>) -> SdkInfo {
    let mut searched: Vec<String> = Vec::new();

    if let Some(exp) = explicit_sdk.filter(|s| !s.is_empty()) {
        let abs_exp = abs_path(exp);
        let abs_str = abs_exp.to_string_lossy().into_owned();
        searched.push(abs_str.clone());
        if abs_exp.is_dir() {
            return SdkInfo::inspect_dir(&abs_exp, "explicit", searched);
        }
        return SdkInfo {
            found: false,
            path: Some(abs_str),
            source: "explicit-missing".to_string(),
            searched_paths: searched,
            has_headers: false,
            has_libs: false,
            has_frameworks: false,
        };
    }

    if let Ok(env_sdk) = env::var("ONIX_IOS_SDK")
        && !env_sdk.is_empty()
    {
        searched.push(env_sdk.clone());
        let p = PathBuf::from(&env_sdk);
        if p.is_dir() {
            return SdkInfo::inspect_dir(&p, "env:ONIX_IOS_SDK", searched);
        }
    }

    let xdg_data = env::var("XDG_DATA_HOME")
        .ok()
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| home_dir().join(".local").join("share"));

    let mut patterns: Vec<(String, &str)> = Vec::new();
    if let Ok(x86sim_data) = env::var("X86SIM_DATA")
        && !x86sim_data.is_empty()
    {
        patterns.push((
            PathBuf::from(x86sim_data)
                .join("runtimes")
                .join("ios-*")
                .join("RuntimeRoot")
                .to_string_lossy()
                .into_owned(),
            "x86sim_data",
        ));
    }
    patterns.push((
        xdg_data
            .join("x86sim")
            .join("runtimes")
            .join("ios-*")
            .join("RuntimeRoot")
            .to_string_lossy()
            .into_owned(),
        "xdg_x86sim_runtime",
    ));
    patterns.push((
        xdg_data
            .join("onix-darwin")
            .join("runtimes")
            .join("ios-*")
            .join("RuntimeRoot")
            .to_string_lossy()
            .into_owned(),
        "xdg_onix_runtime",
    ));
    patterns.push((
        xdg_data
            .join("onix-darwin")
            .join("vault")
            .join("runtimes")
            .join("ios-*")
            .join("RuntimeRoot")
            .to_string_lossy()
            .into_owned(),
        "xdg_vault_runtime",
    ));
    patterns.push((
        xdg_data
            .join("onix-darwin")
            .join("sdk")
            .join("iPhoneSimulator*.sdk")
            .to_string_lossy()
            .into_owned(),
        "xdg_onix_sdk",
    ));

    for (pat, source) in patterns {
        searched.push(pat.clone());
        let mut matches: Vec<PathBuf> = glob_paths(&pat)
            .into_iter()
            .filter(|p| p.is_dir())
            .collect();
        matches.sort();
        matches.reverse();
        if let Some(best) = matches.into_iter().next() {
            return SdkInfo::inspect_dir(&best, source, searched);
        }
    }

    SdkInfo {
        found: false,
        path: None,
        source: "missing".to_string(),
        searched_paths: searched,
        has_headers: false,
        has_libs: false,
        has_frameworks: false,
    }
}

#[derive(Debug, Clone)]
pub struct AvailableToolchains {
    pub swiftc: Option<String>,
    pub clang: Option<String>,
    pub ld64_lld: Option<String>,
    pub zig: Option<String>,
    pub swift_ios_sdks: Vec<String>,
}

impl AvailableToolchains {
    pub fn to_json(&self) -> Value {
        json!({
            "swiftc": self.swiftc,
            "clang": self.clang,
            "ld64_lld": self.ld64_lld,
            "zig": self.zig,
            "swift_ios_sdks": self.swift_ios_sdks,
        })
    }
}

pub fn detect_local_toolchains(
    clang_bin: Option<&str>,
    lld_bin: Option<&str>,
    swiftc_bin: Option<&str>,
    zig_bin: Option<&str>,
) -> AvailableToolchains {
    let swiftc = resolve_tool(swiftc_bin, &["swiftc"]);
    let clang = resolve_tool(clang_bin, &["clang"]);
    let ld64_lld = resolve_tool(lld_bin, &["ld64.lld", "lld"]);
    let zig = resolve_tool(zig_bin, &["zig"]);

    let mut swift_sdks: Vec<String> = Vec::new();
    if let Ok(env_sdk) = env::var("SWIFT_IOS_SDK")
        && !env_sdk.is_empty()
    {
        swift_sdks.push(env_sdk);
    }
    let swiftpm_dir = home_dir().join(".swiftpm").join("swift-sdks");
    if swiftpm_dir.is_dir()
        && let Ok(rd) = fs::read_dir(&swiftpm_dir)
    {
        let mut names: Vec<String> = rd
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        for entry in names {
            let low = entry.to_ascii_lowercase();
            if low.contains("ios") || low.contains("simulator") {
                swift_sdks.push(swiftpm_dir.join(entry).to_string_lossy().into_owned());
            }
        }
    }

    AvailableToolchains {
        swiftc,
        clang,
        ld64_lld,
        zig,
        swift_ios_sdks: swift_sdks,
    }
}

pub fn build_remote_mac_fallback(
    project: &ProjectInfo,
    remote_mac: Option<&str>,
    out_bundle: &Path,
    ssh_bin: &str,
) -> Value {
    let host = remote_mac.unwrap_or("<MAC_HOST>");
    let app_name = &project.name;
    let scheme = &project.scheme;
    let remote_dir = format!("~/Library/Caches/onix-ios-catalog/builds/{app_name}");

    let mut xcodebuild_args = vec!["xcodebuild".to_string()];
    if let Some(ws) = &project.xcworkspace {
        xcodebuild_args.push("-workspace".to_string());
        xcodebuild_args.push(
            ws.file_name()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_default(),
        );
    } else if let Some(xp) = &project.xcodeproj {
        xcodebuild_args.push("-project".to_string());
        xcodebuild_args.push(
            xp.file_name()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_default(),
        );
    }
    xcodebuild_args.extend(
        [
            "-scheme",
            scheme.as_str(),
            "-sdk",
            "iphonesimulator",
            "-destination",
            "generic/platform=iOS Simulator",
            "-arch",
            "arm64",
            "-derivedDataPath",
            ".onix-derived",
            "build",
        ]
        .into_iter()
        .map(String::from),
    );

    let xcodebuild_cmd_str = shell_join(&xcodebuild_args);
    let remote_shell = format!("mkdir -p {remote_dir} && cd {remote_dir} && {xcodebuild_cmd_str}");
    let ssh_cmd = vec![ssh_bin.to_string(), host.to_string(), remote_shell];
    let rsync_push = vec![
        "rsync".to_string(),
        "-az".to_string(),
        "--delete".to_string(),
        format!("{}/", project.dir.display()),
        format!("{host}:{remote_dir}/"),
    ];
    let rsync_pull = vec![
        "rsync".to_string(),
        "-az".to_string(),
        format!(
            "{host}:{remote_dir}/.onix-derived/Build/Products/Debug-iphonesimulator/{app_name}.app/"
        ),
        format!("{}/", out_bundle.display()),
    ];

    json!({
        "configured": remote_mac.is_some(),
        "host": host,
        "remote_dir": remote_dir,
        "xcodebuild_args": xcodebuild_args,
        "xcodebuild_command": xcodebuild_cmd_str,
        "ssh_command": ssh_cmd,
        "rsync_push": rsync_push,
        "rsync_pull": rsync_pull,
    })
}

pub fn build_bundle_info_plist_dict(project: &ProjectInfo) -> plist::Dictionary {
    let app_name = &project.name;
    let ios_ver = &project.ios_version;
    let mut merged = project.info_plist_data.clone();

    let defaults: Vec<(&str, plist::Value)> = vec![
        (
            "CFBundleDevelopmentRegion",
            plist::Value::String("en".to_string()),
        ),
        (
            "CFBundleDisplayName",
            plist::Value::String(app_name.clone()),
        ),
        ("CFBundleExecutable", plist::Value::String(app_name.clone())),
        (
            "CFBundleIdentifier",
            plist::Value::String(project.bundle_id.clone()),
        ),
        (
            "CFBundleInfoDictionaryVersion",
            plist::Value::String("6.0".to_string()),
        ),
        ("CFBundleName", plist::Value::String(app_name.clone())),
        (
            "CFBundlePackageType",
            plist::Value::String("APPL".to_string()),
        ),
        (
            "CFBundleShortVersionString",
            plist::Value::String("0.1.0".to_string()),
        ),
        ("CFBundleVersion", plist::Value::String("1".to_string())),
        ("LSRequiresIPhoneOS", plist::Value::Boolean(true)),
        ("MinimumOSVersion", plist::Value::String(ios_ver.clone())),
        (
            "UIDeviceFamily",
            plist::Value::Array(vec![plist::Value::from(1i64), plist::Value::from(2i64)]),
        ),
        (
            "DTPlatformName",
            plist::Value::String("iphonesimulator".to_string()),
        ),
        (
            "DTSDKName",
            plist::Value::String(format!("iphonesimulator{ios_ver}")),
        ),
        (
            "CFBundleSupportedPlatforms",
            plist::Value::Array(vec![plist::Value::String("iPhoneSimulator".to_string())]),
        ),
    ];

    for (k, v) in defaults {
        if !merged.contains_key(k) {
            merged.insert(k.to_string(), v);
        }
    }
    merged.insert(
        "CFBundleExecutable".to_string(),
        plist::Value::String(app_name.clone()),
    );
    merged.insert(
        "CFBundleIdentifier".to_string(),
        plist::Value::String(project.bundle_id.clone()),
    );
    if let Some(icon) = &project.icon {
        let has_icon = !plist_str(&merged, "CFBundleIconFile").is_empty();
        if !has_icon
            && let Some(bn) = icon.file_name().and_then(|s| s.to_str())
        {
            merged.insert(
                "CFBundleIconFile".to_string(),
                plist::Value::String(bn.to_string()),
            );
        }
    }
    merged
}

pub struct BundleMeta {
    pub info_plist_path: PathBuf,
    pub plist_format: String,
    pub icon_path: Option<PathBuf>,
}

pub fn assemble_app_bundle_metadata(
    app_bundle: &Path,
    project: &ProjectInfo,
    plist_format: &str,
) -> Result<BundleMeta, CatalogError> {
    fs::create_dir_all(app_bundle).map_err(|e| {
        CatalogError::new(
            format!("Failed creating app bundle '{}': {e}", app_bundle.display()),
            1,
        )
    })?;
    let plist_dict = build_bundle_info_plist_dict(project);
    let plist_path = app_bundle.join("Info.plist");
    write_plist_dict(&plist_path, &plist_dict, plist_format == "binary")?;

    let mut copied_icon: Option<PathBuf> = None;
    if let Some(icon) = &project.icon
        && icon.is_file()
        && let Some(bn) = icon.file_name()
    {
        let dest_icon = app_bundle.join(bn);
        if abs_path(icon) != abs_path(&dest_icon) {
            fs::copy(icon, &dest_icon).map_err(|e| {
                CatalogError::new(
                    format!("Failed copying icon '{}': {e}", icon.display()),
                    1,
                )
            })?;
        }
        copied_icon = Some(dest_icon);
    }

    Ok(BundleMeta {
        info_plist_path: plist_path,
        plist_format: plist_format.to_string(),
        icon_path: copied_icon,
    })
}

pub fn lld_darwin_prefix(lld_path: &str) -> Vec<String> {
    let base = Path::new(lld_path)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("");
    if base == "lld" {
        vec![
            lld_path.to_string(),
            "-flavor".to_string(),
            "darwin".to_string(),
        ]
    } else {
        vec![lld_path.to_string()]
    }
}

pub struct ZeroMacBuildParams<'a> {
    pub clang_path: &'a str,
    pub lld_path: &'a str,
    pub target_triple: &'a str,
    pub ios_ver: &'a str,
    pub c_sources: &'a [PathBuf],
    pub include_dirs: &'a [PathBuf],
    pub work_dir: &'a Path,
    pub exec_out: &'a Path,
}

pub fn build_zero_mac_clang_commands(
    params: &ZeroMacBuildParams<'_>,
) -> (PathBuf, Vec<Vec<String>>) {
    let tbd_path = params.work_dir.join("libSystem.B.tbd");
    let mut cmds: Vec<Vec<String>> = Vec::new();
    let mut objs: Vec<String> = Vec::new();

    for (idx, src) in params.c_sources.iter().enumerate() {
        let base = src
            .file_name()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| "unit.c".to_string());
        let obj = params
            .work_dir
            .join(format!("unit_{idx}_{base}.o"))
            .to_string_lossy()
            .into_owned();
        objs.push(obj.clone());

        let mut c_cmd = vec![
            params.clang_path.to_string(),
            format!("--target={}", params.target_triple),
            "-O2".to_string(),
            "-nostdlibinc".to_string(),
            "-fno-stack-protector".to_string(),
        ];
        for inc in params.include_dirs {
            c_cmd.push("-I".to_string());
            c_cmd.push(inc.to_string_lossy().into_owned());
        }
        c_cmd.extend([
            "-c".to_string(),
            src.to_string_lossy().into_owned(),
            "-o".to_string(),
            obj,
        ]);
        cmds.push(c_cmd);
    }

    let mut l_cmd = lld_darwin_prefix(params.lld_path);
    l_cmd.extend([
        "-arch".to_string(),
        "arm64".to_string(),
        "-platform_version".to_string(),
        "ios-simulator".to_string(),
        params.ios_ver.to_string(),
        params.ios_ver.to_string(),
        "-e".to_string(),
        "_main".to_string(),
        "-o".to_string(),
        params.exec_out.to_string_lossy().into_owned(),
    ]);
    l_cmd.extend(objs);
    l_cmd.push(tbd_path.to_string_lossy().into_owned());
    cmds.push(l_cmd);

    (tbd_path, cmds)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::TempDir;
    use crate::scaffold::scaffold_c_gui_project;

    #[test]
    fn test_render_cleanroom_libsystem_tbd() {
        let tbd = render_cleanroom_libsystem_tbd(CLEANROOM_LIBSYSTEM_TBD_SYMBOLS);
        assert!(tbd.starts_with("--- !tapi-tbd\n"));
        assert!(tbd.contains("tbd-version:           4"));
        assert!(tbd.contains("'/usr/lib/libSystem.B.dylib'"));
        assert!(tbd.contains("      - _mmap\n"));
        assert!(tbd.contains("      - _recvmsg\n"));
        assert!(tbd.ends_with("...\n"));
    }

    #[test]
    fn test_inspect_scaffolded_c_project() {
        let tmp = TempDir::new("onix-proj-test-").expect("tmp");
        let dir = tmp.path().join("CardApp");
        scaffold_c_gui_project(&dir.to_string_lossy(), Some("CardApp"), None, 640, 480, true)
            .expect("scaffold");
        let info = inspect_ios_project(&dir.to_string_lossy(), None, None, None, Some("17.0"))
            .expect("inspect");
        assert_eq!(info.name, "CardApp");
        assert_eq!(info.bundle_id, "dev.onixos.cardapp");
        assert_eq!(info.language, "c");
        assert_eq!(info.c_sources.len(), 1);
    }

    #[test]
    fn test_discover_explicit_sdk() {
        let tmp = TempDir::new("onix-sdk-test-").expect("tmp");
        fs::create_dir_all(tmp.path().join("System/Library/Frameworks")).expect("mkdir");
        let found = discover_ios_sdk(Some(&tmp.path().to_string_lossy()));
        assert!(found.found);
        assert_eq!(found.source, "explicit");
        assert!(found.has_frameworks);

        let missing = discover_ios_sdk(Some(&tmp.path().join("nope").to_string_lossy()));
        assert!(!missing.found);
        assert_eq!(missing.source, "explicit-missing");
    }
}
