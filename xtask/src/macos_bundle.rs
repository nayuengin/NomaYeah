//! Builds, ad-hoc signs, packages, and verifies the macOS Apple Silicon (`aarch64-apple-darwin`)
//! `.app` bundle archive (`NomaYeah_<version>_macos-arm64.zip`).
//!
//! Policy:
//! - Target architecture: Apple Silicon (`aarch64-apple-darwin`) only.
//! - Signing: ad-hoc signature (`codesign --force --sign -`), no Apple Developer ID / no notarization.
//! - Bundle contents: `NomaYeah.app` with GUI (`Contents/MacOS/nomayeah`), companion MCP stdio
//!   server (`Contents/MacOS/nomayeah-mcp`), `Contents/Info.plist`, `Contents/Resources/AppIcon.icns`,
//!   and `Contents/Resources/legal/` (MIT license, `THIRD_PARTY_NOTICES.md`, `MACOS_RELINK.md`,
//!   and GNU GPL/LGPL license texts).

use std::collections::HashSet;
#[cfg(any(target_os = "macos", test))]
use std::fs;
use std::fs::File;
#[cfg(any(target_os = "macos", test))]
use std::io::{self, BufWriter, Write};
use std::io::{BufReader, Read};
use std::path::{Path, PathBuf};

#[cfg(any(target_os = "macos", test))]
use zip::write::SimpleFileOptions;
#[cfg(any(target_os = "macos", test))]
use zip::{CompressionMethod, DateTime, ZipWriter};
use zip::{System, ZipArchive};

#[cfg(any(target_os = "macos", test))]
use crate::bundle::PackagerContract;
use crate::bundle::{self, MAIN_BINARY_NAME, MCP_BINARY_NAME};
use crate::dist_build::{DIST_PROFILE, MACOS_MIN_SYSTEM_VERSION};
use crate::release::relink_kit::validate_archive_path;
use crate::{fs_safety, repo_root};

/// Top-level macOS application bundle directory name inside the release ZIP.
pub const MACOS_APP_BUNDLE_DIR: &str = "NomaYeah.app";

/// Required `(source_path, bundle_resources_target_path)` legal documents shipped inside
/// `NomaYeah.app/Contents/Resources/`.
pub const MACOS_LEGAL_RESOURCES: [(&str, &str); 7] = [
    ("LICENSE", "legal/LICENSE-MIT.txt"),
    ("THIRD_PARTY_NOTICES.md", "legal/THIRD_PARTY_NOTICES.md"),
    ("docs/MACOS_RELINK.md", "legal/MACOS_RELINK.md"),
    ("licenses/GNU-GPL-3.0.txt", "legal/licenses/GNU-GPL-3.0.txt"),
    (
        "licenses/GNU-LGPL-2.0.txt",
        "legal/licenses/GNU-LGPL-2.0.txt",
    ),
    (
        "licenses/GNU-LGPL-2.1.txt",
        "legal/licenses/GNU-LGPL-2.1.txt",
    ),
    (
        "licenses/GNU-LGPL-3.0.txt",
        "legal/licenses/GNU-LGPL-3.0.txt",
    ),
];

#[cfg(any(target_os = "macos", test))]
const DEFAULT_COPYRIGHT: &str = "Copyright (c) 2026 nayuengin";
#[cfg(any(target_os = "macos", test))]
const UNIX_REGULAR_FILE_MODE: u32 = 0o100644;
#[cfg(any(target_os = "macos", test))]
const UNIX_EXECUTABLE_FILE_MODE: u32 = 0o100755;
const UNIX_FILE_TYPE_MASK: u32 = 0o170000;
const UNIX_S_IFREG: u32 = 0o100000;
const ICNS_MAGIC: &[u8; 4] = b"icns";

const BUNDLE_USAGE: &str = "usage: cargo xtask bundle-macos [--out-dir <dir>]";
const VERIFY_USAGE: &str =
    "usage: cargo xtask verify-macos-bundle --zip <path> --expected-version <X.Y.Z>";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MacosBundleOptions {
    pub out_dir: PathBuf,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifyMacosBundleOptions {
    pub zip_path: PathBuf,
    pub expected_version: String,
}

pub fn run_bundle(args: &[&str]) -> Result<(), String> {
    let root = repo_root();
    let options = parse_bundle_args(args, &root)?;
    let archive = build_macos_bundle(&root, &options.out_dir)?;
    println!("{}", archive.display());
    Ok(())
}

pub fn run_verify(args: &[&str]) -> Result<(), String> {
    let options = parse_verify_args(args)?;
    verify_macos_bundle(&options.zip_path, &options.expected_version)?;
    println!(
        "Verified macOS arm64 app bundle archive: {}",
        options.zip_path.display()
    );
    Ok(())
}

pub fn parse_bundle_args(args: &[&str], root: &Path) -> Result<MacosBundleOptions, String> {
    let mut out_dir: Option<PathBuf> = None;
    let mut index = 0;
    while index < args.len() {
        match args[index] {
            "--out-dir" => {
                let value = args
                    .get(index + 1)
                    .ok_or_else(|| format!("missing value for --out-dir\n{BUNDLE_USAGE}"))?;
                if value.is_empty() {
                    return Err(format!("--out-dir must not be empty\n{BUNDLE_USAGE}"));
                }
                out_dir = Some(PathBuf::from(value));
                index += 2;
            }
            "--help" | "-h" => return Err(BUNDLE_USAGE.to_owned()),
            other => return Err(format!("unknown argument `{other}`\n{BUNDLE_USAGE}")),
        }
    }

    let out_dir = match out_dir {
        Some(path) if path.is_absolute() => path,
        Some(path) => std::env::current_dir()
            .map_err(|error| format!("cannot resolve current directory: {error}"))?
            .join(path),
        None => root
            .join("target")
            .join(DIST_PROFILE)
            .join("bundle")
            .join("macos"),
    };

    Ok(MacosBundleOptions { out_dir })
}

pub fn parse_verify_args(args: &[&str]) -> Result<VerifyMacosBundleOptions, String> {
    let mut zip_path: Option<PathBuf> = None;
    let mut expected_version: Option<String> = None;
    let mut index = 0;
    while index < args.len() {
        match args[index] {
            "--zip" => {
                let value = args
                    .get(index + 1)
                    .ok_or_else(|| format!("missing value for --zip\n{VERIFY_USAGE}"))?;
                if value.is_empty() {
                    return Err(format!("--zip must not be empty\n{VERIFY_USAGE}"));
                }
                zip_path = Some(PathBuf::from(value));
                index += 2;
            }
            "--expected-version" => {
                let value = args.get(index + 1).ok_or_else(|| {
                    format!("missing value for --expected-version\n{VERIFY_USAGE}")
                })?;
                if value.is_empty() {
                    return Err(format!(
                        "--expected-version must not be empty\n{VERIFY_USAGE}"
                    ));
                }
                expected_version = Some((*value).to_owned());
                index += 2;
            }
            "--help" | "-h" => return Err(VERIFY_USAGE.to_owned()),
            other => return Err(format!("unknown argument `{other}`\n{VERIFY_USAGE}")),
        }
    }

    let zip_path = zip_path.ok_or_else(|| format!("missing required --zip\n{VERIFY_USAGE}"))?;
    let zip_path = if zip_path.is_absolute() {
        zip_path
    } else {
        std::env::current_dir()
            .map_err(|error| format!("cannot resolve current directory: {error}"))?
            .join(zip_path)
    };
    let expected_version = expected_version
        .ok_or_else(|| format!("missing required --expected-version\n{VERIFY_USAGE}"))?;

    Ok(VerifyMacosBundleOptions {
        zip_path,
        expected_version,
    })
}

/// Renders `NomaYeah.app/Contents/Info.plist` with XML-escaped values derived from `Cargo.toml`.
#[cfg(any(target_os = "macos", test))]
pub fn render_info_plist(
    contract: &PackagerContract,
    min_system_version: &str,
    copyright: &str,
) -> String {
    let product = xml_escape(&contract.product_name);
    let executable = xml_escape(&contract.main_binary_name);
    let identifier = xml_escape(&contract.identifier);
    let version = xml_escape(&contract.version);
    let min_os = xml_escape(min_system_version);
    let copyright = xml_escape(copyright);

    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
         <!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n\
         <plist version=\"1.0\">\n\
         <dict>\n\
         \t<key>CFBundleDevelopmentRegion</key>\n\
         \t<string>ja</string>\n\
         \t<key>CFBundleDisplayName</key>\n\
         \t<string>{product}</string>\n\
         \t<key>CFBundleExecutable</key>\n\
         \t<string>{executable}</string>\n\
         \t<key>CFBundleIconFile</key>\n\
         \t<string>AppIcon</string>\n\
         \t<key>CFBundleIdentifier</key>\n\
         \t<string>{identifier}</string>\n\
         \t<key>CFBundleInfoDictionaryVersion</key>\n\
         \t<string>6.0</string>\n\
         \t<key>CFBundleName</key>\n\
         \t<string>{product}</string>\n\
         \t<key>CFBundlePackageType</key>\n\
         \t<string>APPL</string>\n\
         \t<key>CFBundleShortVersionString</key>\n\
         \t<string>{version}</string>\n\
         \t<key>CFBundleVersion</key>\n\
         \t<string>{version}</string>\n\
         \t<key>LSApplicationCategoryType</key>\n\
         \t<string>public.app-category.music</string>\n\
         \t<key>LSMinimumSystemVersion</key>\n\
         \t<string>{min_os}</string>\n\
         \t<key>NSHighResolutionCapable</key>\n\
         \t<true/>\n\
         \t<key>NSHumanReadableCopyright</key>\n\
         \t<string>{copyright}</string>\n\
         </dict>\n\
         </plist>\n"
    )
}

#[cfg(any(target_os = "macos", test))]
fn xml_escape(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for ch in value.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            other => out.push(other),
        }
    }
    out
}

#[cfg(target_os = "macos")]
fn read_copyright_from_manifest(manifest_path: &Path) -> String {
    let Ok(raw) = fs::read_to_string(manifest_path) else {
        return DEFAULT_COPYRIGHT.to_owned();
    };
    let Ok(parsed) = toml::from_str::<toml::Value>(&raw) else {
        return DEFAULT_COPYRIGHT.to_owned();
    };
    parsed
        .get("package")
        .and_then(|v| v.get("metadata"))
        .and_then(|v| v.get("packager"))
        .and_then(|v| v.get("copyright"))
        .and_then(toml::Value::as_str)
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .map(ToOwned::to_owned)
        .unwrap_or_else(|| DEFAULT_COPYRIGHT.to_owned())
}

/// Builds the pathless macOS arm64 distribution binaries, assembles `NomaYeah.app`, ad-hoc signs
/// both the companion MCP server and the `.app` bundle, verifies the staged bundle, and writes
/// `<out_dir>/NomaYeah_<version>_macos-arm64.zip`.
pub fn build_macos_bundle(root: &Path, out_dir: &Path) -> Result<PathBuf, String> {
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (root, out_dir);
        Err("macOS .app bundling is supported on macOS only".to_owned())
    }

    #[cfg(target_os = "macos")]
    {
        macos_host::build_macos_bundle_impl(root, out_dir)
    }
}

/// Validates a packaged macOS `.app` ZIP archive's structure, metadata, icon, legal documents,
/// and (when running on macOS) extracts it via both `ditto` and `unzip`, verifies `arm64` Mach-O
/// slices, verifies ad-hoc `codesign --verify --deep --strict`, and runs `nomayeah-mcp --version`
/// plus a live MCP stdio JSON-RPC `initialize` handshake.
pub fn verify_macos_bundle(zip_path: &Path, expected_version: &str) -> Result<(), String> {
    let root = repo_root();
    let contract = bundle::validate_packager_manifest(&root, &root.join("Cargo.toml"))?;
    verify_zip_structure(zip_path, &contract.identifier, expected_version)?;

    #[cfg(target_os = "macos")]
    {
        macos_host::verify_extracted_macos_bundle(
            zip_path,
            &contract.identifier,
            expected_version,
        )?;
    }

    Ok(())
}

/// Cross-platform structural verification of `NomaYeah_<version>_macos-arm64.zip`.
pub fn verify_zip_structure(
    zip_path: &Path,
    expected_identifier: &str,
    expected_version: &str,
) -> Result<(), String> {
    fs_safety::validate_regular_file(zip_path, "macOS bundle archive", true)?;
    let file = File::open(zip_path).map_err(|error| {
        format!(
            "cannot open macOS bundle archive ({}): {error}",
            zip_path.display()
        )
    })?;
    let mut archive = ZipArchive::new(BufReader::new(file)).map_err(|error| {
        format!(
            "cannot parse macOS bundle ZIP ({}): {error}",
            zip_path.display()
        )
    })?;

    if archive.is_empty() {
        return Err(format!("macOS bundle ZIP is empty: {}", zip_path.display()));
    }

    let app_prefix = format!("{MACOS_APP_BUNDLE_DIR}/");
    let main_entry = format!("{MACOS_APP_BUNDLE_DIR}/Contents/MacOS/{MAIN_BINARY_NAME}");
    let mcp_entry = format!("{MACOS_APP_BUNDLE_DIR}/Contents/MacOS/{MCP_BINARY_NAME}");
    let plist_entry = format!("{MACOS_APP_BUNDLE_DIR}/Contents/Info.plist");
    let icon_entry = format!("{MACOS_APP_BUNDLE_DIR}/Contents/Resources/AppIcon.icns");
    let code_resources_entry =
        format!("{MACOS_APP_BUNDLE_DIR}/Contents/_CodeSignature/CodeResources");

    let mut seen: HashSet<String> = HashSet::new();
    let mut plist_contents: Option<String> = None;
    let mut icon_magic: Option<[u8; 4]> = None;
    let mut has_main_exec = false;
    let mut has_mcp_exec = false;
    let mut has_code_resources = false;

    for index in 0..archive.len() {
        let mut entry = archive.by_index(index).map_err(|error| {
            format!(
                "cannot read macOS bundle ZIP entry #{index} in {}: {error}",
                zip_path.display()
            )
        })?;
        let name = entry
            .name()
            .map_err(|error| {
                format!(
                    "cannot decode macOS bundle ZIP entry #{index} name in {}: {error}",
                    zip_path.display()
                )
            })?
            .into_owned();
        if !seen.insert(name.clone()) {
            return Err(format!("macOS bundle ZIP contains duplicate entry: {name}"));
        }
        validate_archive_path(&name, "macOS bundle ZIP")?;
        if name.ends_with('/') {
            return Err(format!(
                "macOS bundle ZIP must contain regular file entries only, found directory entry: {name}"
            ));
        }
        if !name.starts_with(&app_prefix) {
            return Err(format!(
                "macOS bundle ZIP entry lies outside `{app_prefix}`: {name}"
            ));
        }
        if name.contains(".DS_Store") || name.contains("__MACOSX") {
            return Err(format!(
                "macOS bundle ZIP contains unwanted metadata entry: {name}"
            ));
        }

        let mode = entry.external_attributes() >> 16;
        if entry.system() != System::Unix || (mode & UNIX_FILE_TYPE_MASK) != UNIX_S_IFREG {
            return Err(format!(
                "macOS bundle ZIP entry is not a UNIX regular file (system={:?}, mode={mode:#o}): {name}",
                entry.system()
            ));
        }
        if entry.size() == 0 {
            return Err(format!("macOS bundle ZIP entry is empty: {name}"));
        }

        if name == main_entry {
            if (mode & 0o111) == 0 {
                return Err(format!(
                    "main executable `{name}` lacks Unix executable permission bits (mode={mode:#o})"
                ));
            }
            has_main_exec = true;
        } else if name == mcp_entry {
            if (mode & 0o111) == 0 {
                return Err(format!(
                    "MCP executable `{name}` lacks Unix executable permission bits (mode={mode:#o})"
                ));
            }
            has_mcp_exec = true;
        } else if name == plist_entry {
            let mut text = String::new();
            entry
                .read_to_string(&mut text)
                .map_err(|error| format!("cannot read `{plist_entry}` as UTF-8: {error}"))?;
            plist_contents = Some(text);
        } else if name == icon_entry {
            let mut magic = [0u8; 4];
            entry
                .read_exact(&mut magic)
                .map_err(|error| format!("cannot read `{icon_entry}` header: {error}"))?;
            icon_magic = Some(magic);
        } else if name == code_resources_entry {
            has_code_resources = true;
        }
    }

    if !has_main_exec {
        return Err(format!(
            "macOS bundle ZIP missing executable `{main_entry}`"
        ));
    }
    if !has_mcp_exec {
        return Err(format!("macOS bundle ZIP missing executable `{mcp_entry}`"));
    }
    if !has_code_resources {
        return Err(format!(
            "macOS bundle ZIP missing ad-hoc signature seal `{code_resources_entry}`"
        ));
    }

    let plist =
        plist_contents.ok_or_else(|| format!("macOS bundle ZIP missing `{plist_entry}`"))?;
    for required in [
        format!("<key>CFBundleIdentifier</key>\n\t<string>{expected_identifier}</string>"),
        format!("<key>CFBundleExecutable</key>\n\t<string>{MAIN_BINARY_NAME}</string>"),
        format!("<key>CFBundleShortVersionString</key>\n\t<string>{expected_version}</string>"),
        format!("<key>CFBundleVersion</key>\n\t<string>{expected_version}</string>"),
        "<key>CFBundleIconFile</key>\n\t<string>AppIcon</string>".to_owned(),
        format!("<key>LSMinimumSystemVersion</key>\n\t<string>{MACOS_MIN_SYSTEM_VERSION}</string>"),
    ] {
        if !plist.contains(&required) {
            return Err(format!(
                "`{plist_entry}` missing required plist entry `{required}`"
            ));
        }
    }

    match icon_magic {
        Some(magic) if &magic == ICNS_MAGIC => {}
        Some(magic) => {
            return Err(format!(
                "`{icon_entry}` has invalid ICNS magic header: {magic:?}"
            ));
        }
        None => return Err(format!("macOS bundle ZIP missing `{icon_entry}`")),
    }

    for (_, target_rel) in MACOS_LEGAL_RESOURCES {
        let full = format!("{MACOS_APP_BUNDLE_DIR}/Contents/Resources/{target_rel}");
        if !seen.contains(&full) {
            return Err(format!(
                "macOS bundle ZIP missing required legal document `{full}`"
            ));
        }
    }

    Ok(())
}

/// Packages an assembled `NomaYeah.app` directory into a deterministic symlink-free ZIP archive
/// with top-level `NomaYeah.app/...` entries and preserved executable bits on `Contents/MacOS/*`.
#[cfg(any(target_os = "macos", test))]
pub fn zip_app_bundle_deterministically(app_dir: &Path, output_zip: &Path) -> Result<(), String> {
    fs_safety::validate_tree(app_dir, "macOS app bundle")?;
    fs_safety::validate_directory_parent(output_zip, "macOS bundle archive")?;

    let mut files: Vec<(String, PathBuf)> = Vec::new();
    collect_bundle_files(app_dir, MACOS_APP_BUNDLE_DIR, &mut files)?;
    files.sort_by(|a, b| a.0.as_bytes().cmp(b.0.as_bytes()));

    let fixed_dt = DateTime::from_date_and_time(2026, 1, 1, 0, 0, 0)
        .map_err(|error| format!("invalid fixed ZIP timestamp: {error}"))?;
    let base_options = SimpleFileOptions::default()
        .compression_method(CompressionMethod::Deflated)
        .compression_level(Some(9))
        .system(System::Unix)
        .last_modified_time(fixed_dt);

    let file = File::create(output_zip).map_err(|error| {
        format!(
            "cannot create macOS bundle ZIP ({}): {error}",
            output_zip.display()
        )
    })?;
    let mut writer = ZipWriter::new(BufWriter::new(file));

    let macos_bin_prefix = format!("{MACOS_APP_BUNDLE_DIR}/Contents/MacOS/");
    for (relative, full_path) in files {
        let mode = if relative.starts_with(&macos_bin_prefix) {
            UNIX_EXECUTABLE_FILE_MODE
        } else {
            UNIX_REGULAR_FILE_MODE
        };
        let options = base_options.external_attributes(mode << 16);
        writer.start_file(&relative, options).map_err(|error| {
            format!(
                "cannot start ZIP entry `{relative}` in {}: {error}",
                output_zip.display()
            )
        })?;
        let mut input = File::open(&full_path).map_err(|error| {
            format!(
                "cannot open bundle file for ZIP ({}): {error}",
                full_path.display()
            )
        })?;
        io::copy(&mut input, &mut writer)
            .map_err(|error| format!("failed writing ZIP entry `{relative}`: {error}"))?;
    }

    let mut buffered = writer.finish().map_err(|error| {
        format!(
            "failed finalizing macOS bundle ZIP ({}): {error}",
            output_zip.display()
        )
    })?;
    buffered.flush().map_err(|error| {
        format!(
            "failed flushing macOS bundle ZIP ({}): {error}",
            output_zip.display()
        )
    })?;
    Ok(())
}

#[cfg(any(target_os = "macos", test))]
fn collect_bundle_files(
    dir: &Path,
    prefix: &str,
    out: &mut Vec<(String, PathBuf)>,
) -> Result<(), String> {
    let entries = fs::read_dir(dir).map_err(|error| {
        format!(
            "cannot read macOS app bundle directory ({}): {error}",
            dir.display()
        )
    })?;
    for entry_result in entries {
        let entry = entry_result.map_err(|error| {
            format!(
                "cannot inspect macOS app bundle entry ({}): {error}",
                dir.display()
            )
        })?;
        let name = entry.file_name().into_string().map_err(|_| {
            format!(
                "macOS app bundle contains non-UTF-8 entry under {}",
                dir.display()
            )
        })?;
        let path = entry.path();
        let meta = fs::symlink_metadata(&path).map_err(|error| {
            format!(
                "cannot inspect macOS app bundle entry ({}): {error}",
                path.display()
            )
        })?;
        if fs_safety::is_link_like(&meta) {
            return Err(format!(
                "macOS app bundle contains a symlink: {}",
                path.display()
            ));
        }
        let rel = format!("{prefix}/{name}");
        if meta.file_type().is_dir() {
            collect_bundle_files(&path, &rel, out)?;
        } else if meta.file_type().is_file() {
            out.push((rel, path));
        } else {
            return Err(format!(
                "macOS app bundle contains a special filesystem entry: {}",
                path.display()
            ));
        }
    }
    Ok(())
}

#[cfg(target_os = "macos")]
mod macos_host {
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    use std::path::{Path, PathBuf};

    use super::{
        read_copyright_from_manifest, render_info_plist, verify_zip_structure,
        zip_app_bundle_deterministically, ICNS_MAGIC, MACOS_APP_BUNDLE_DIR, MACOS_LEGAL_RESOURCES,
    };
    use crate::bundle::{MAIN_BINARY_NAME, MCP_BINARY_NAME};
    use crate::dist_build::{self, AuditPolicy, MACOS_MIN_SYSTEM_VERSION};
    use crate::installer_smoke;
    use crate::release::contract::{expected_macos_asset_name, sha256_hex};
    use crate::{fs_safety, tool_command};

    const ICONSET_SIZES: [(&str, u32); 10] = [
        ("icon_16x16.png", 16),
        ("icon_16x16@2x.png", 32),
        ("icon_32x32.png", 32),
        ("icon_32x32@2x.png", 64),
        ("icon_128x128.png", 128),
        ("icon_128x128@2x.png", 256),
        ("icon_256x256.png", 256),
        ("icon_256x256@2x.png", 512),
        ("icon_512x512.png", 512),
        ("icon_512x512@2x.png", 1024),
    ];

    pub fn build_macos_bundle_impl(root: &Path, out_dir: &Path) -> Result<PathBuf, String> {
        let built = dist_build::build_macos_dist_binaries(root)?;
        let contract = built.contract;

        eprintln!("==> auditing macOS bundled legal resources for host personal paths");
        for (src, _) in MACOS_LEGAL_RESOURCES {
            let legal_path = root.join(src);
            let report =
                dist_build::audit_file(&legal_path, &built.env, AuditPolicy::BUNDLED_ARTIFACT)?;
            if report.has_failure(AuditPolicy::BUNDLED_ARTIFACT) {
                return Err(format!(
                    "bundled macOS legal resource failed personal-path audit:\n{}",
                    dist_build::format_audit_failure(&report, AuditPolicy::BUNDLED_ARTIFACT)
                ));
            }
        }

        ensure_clean_output_dir(out_dir)?;
        let staging = tempfile::Builder::new()
            .prefix(".macos-bundle-staging-")
            .tempdir_in(out_dir)
            .map_err(|error| {
                format!(
                    "cannot create macOS staging directory under {}: {error}",
                    out_dir.display()
                )
            })?;

        let app_dir = staging.path().join(MACOS_APP_BUNDLE_DIR);
        let contents_dir = app_dir.join("Contents");
        let macos_dir = contents_dir.join("MacOS");
        let resources_dir = contents_dir.join("Resources");
        fs::create_dir_all(&macos_dir).map_err(|error| {
            format!(
                "cannot create Contents/MacOS ({}): {error}",
                macos_dir.display()
            )
        })?;
        fs::create_dir_all(&resources_dir).map_err(|error| {
            format!(
                "cannot create Contents/Resources ({}): {error}",
                resources_dir.display()
            )
        })?;

        // 1. Copy compiled arm64 binaries with executable permissions (0o755).
        let main_src = built.dist_dir.join(&contract.main_binary_name);
        let main_dst = macos_dir.join(&contract.main_binary_name);
        fs_safety::copy_regular_file(&main_src, &main_dst, "macOS main executable")?;
        set_executable(&main_dst)?;

        for companion in &contract.companion_binaries {
            let src = built.dist_dir.join(companion);
            let dst = macos_dir.join(companion);
            fs_safety::copy_regular_file(&src, &dst, "macOS companion executable")?;
            set_executable(&dst)?;
        }

        // 2. Write Contents/Info.plist.
        let copyright = read_copyright_from_manifest(&root.join("Cargo.toml"));
        let plist = render_info_plist(&contract, MACOS_MIN_SYSTEM_VERSION, &copyright);
        fs::write(contents_dir.join("Info.plist"), plist.as_bytes())
            .map_err(|error| format!("cannot write Info.plist: {error}"))?;

        // 3. Generate Contents/Resources/AppIcon.icns from assets/icons/source.png.
        let source_png = root.join("assets/icons/source.png");
        let icns_path = resources_dir.join("AppIcon.icns");
        generate_app_icon_icns(&source_png, &icns_path, staging.path())?;

        // 4. Copy required legal resources into Contents/Resources/legal/.
        for (src_rel, dst_rel) in MACOS_LEGAL_RESOURCES {
            let src = root.join(src_rel);
            let dst = resources_dir.join(dst_rel);
            if let Some(parent) = dst.parent() {
                fs::create_dir_all(parent).map_err(|error| {
                    format!(
                        "cannot create macOS legal directory ({}): {error}",
                        parent.display()
                    )
                })?;
            }
            fs_safety::copy_regular_file(&src, &dst, "macOS legal document")?;
        }

        // 5. Ad-hoc code sign inside-out: companion binary first, then outer .app bundle.
        let mcp_dst = macos_dir.join(MCP_BINARY_NAME);
        let mcp_identifier = format!("{}.mcp", contract.identifier);
        eprintln!(
            "==> ad-hoc signing companion binary ({mcp_identifier}) and bundle ({})",
            contract.identifier
        );
        run_checked(
            "codesign",
            &[
                "--force",
                "--sign",
                "-",
                "--identifier",
                &mcp_identifier,
                mcp_dst.to_str().ok_or("non-UTF-8 MCP path")?,
            ],
        )?;
        run_checked(
            "codesign",
            &[
                "--force",
                "--sign",
                "-",
                app_dir.to_str().ok_or("non-UTF-8 .app path")?,
            ],
        )?;
        verify_codesign_and_arch(&app_dir, &contract.identifier)?;

        // 6. Package into deterministic ZIP.
        let zip_name = expected_macos_asset_name(&contract.product_name, &contract.version);
        let final_zip = out_dir.join(&zip_name);
        if final_zip.exists() {
            fs::remove_file(&final_zip).map_err(|error| {
                format!(
                    "cannot replace existing macOS bundle ZIP ({}): {error}",
                    final_zip.display()
                )
            })?;
        }
        zip_app_bundle_deterministically(&app_dir, &final_zip)?;
        verify_zip_structure(&final_zip, &contract.identifier, &contract.version)?;

        let digest = sha256_hex(&final_zip)?;
        let size = fs::metadata(&final_zip).map(|m| m.len()).unwrap_or(0);
        eprintln!(
            "==> macOS arm64 bundle ready: {} ({size} bytes, sha256={digest})",
            final_zip.display()
        );
        drop(staging);
        Ok(final_zip)
    }

    pub fn verify_extracted_macos_bundle(
        zip_path: &Path,
        expected_identifier: &str,
        expected_version: &str,
    ) -> Result<(), String> {
        let zip_str = zip_path
            .to_str()
            .ok_or_else(|| format!("non-UTF-8 zip path: {}", zip_path.display()))?;

        // 1. Verify extraction via Apple's `ditto -x -k` (Finder Archive Utility equivalent).
        let ditto_dir = tempfile::Builder::new()
            .prefix("nomayeah-macos-ditto-")
            .tempdir()
            .map_err(|error| format!("cannot create ditto verification tempdir: {error}"))?;
        let ditto_str = ditto_dir
            .path()
            .to_str()
            .ok_or("non-UTF-8 ditto extract path")?;
        run_checked("ditto", &["-x", "-k", zip_str, ditto_str])?;
        let ditto_app = ditto_dir.path().join(MACOS_APP_BUNDLE_DIR);
        verify_codesign_and_arch(&ditto_app, expected_identifier)?;
        verify_mcp_runtime(&ditto_app, expected_version)?;

        // 2. Also verify extraction via standard CLI `unzip -q` preserves signature and exec bits.
        let unzip_dir = tempfile::Builder::new()
            .prefix("nomayeah-macos-unzip-")
            .tempdir()
            .map_err(|error| format!("cannot create unzip verification tempdir: {error}"))?;
        let unzip_str = unzip_dir
            .path()
            .to_str()
            .ok_or("non-UTF-8 unzip extract path")?;
        run_checked("unzip", &["-q", zip_str, "-d", unzip_str])?;
        let unzip_app = unzip_dir.path().join(MACOS_APP_BUNDLE_DIR);
        verify_codesign_and_arch(&unzip_app, expected_identifier)?;

        Ok(())
    }

    fn verify_codesign_and_arch(app_dir: &Path, expected_identifier: &str) -> Result<(), String> {
        let app_str = app_dir
            .to_str()
            .ok_or_else(|| format!("non-UTF-8 app path: {}", app_dir.display()))?;
        let main_bin = app_dir.join("Contents/MacOS").join(MAIN_BINARY_NAME);
        let mcp_bin = app_dir.join("Contents/MacOS").join(MCP_BINARY_NAME);
        let main_str = main_bin.to_str().ok_or("non-UTF-8 main binary path")?;
        let mcp_str = mcp_bin.to_str().ok_or("non-UTF-8 mcp binary path")?;

        for (label, bin_str) in [(MAIN_BINARY_NAME, main_str), (MCP_BINARY_NAME, mcp_str)] {
            let archs = run_captured("lipo", &["-archs", bin_str])?;
            if archs.trim() != "arm64" {
                return Err(format!(
                    "expected `{label}` Mach-O arch `arm64`, found `{}`",
                    archs.trim()
                ));
            }
            eprintln!("  arch OK: {label} = {}", archs.trim());
        }

        run_checked(
            "codesign",
            &["--verify", "--deep", "--strict", "--verbose=2", app_str],
        )?;
        run_checked(
            "codesign",
            &["--verify", "--strict", "--verbose=2", mcp_str],
        )?;

        // `codesign -dvv` writes signature metadata to stderr.
        let output = tool_command("codesign")
            .args(["-dvv", app_str])
            .output()
            .map_err(|error| format!("cannot run `codesign -dvv`: {error}"))?;
        if !output.status.success() {
            return Err(format!(
                "`codesign -dvv {app_str}` failed ({}): {}",
                output.status,
                String::from_utf8_lossy(&output.stderr).trim()
            ));
        }
        let info = format!(
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        let expected_id_line = format!("Identifier={expected_identifier}");
        if !info.contains(&expected_id_line) {
            return Err(format!(
                "`codesign -dvv` did not report `{expected_id_line}`:\n{info}"
            ));
        }
        if !info.contains("Signature=adhoc") {
            return Err(format!(
                "`codesign -dvv` did not confirm ad-hoc signature (`Signature=adhoc`):\n{info}"
            ));
        }
        eprintln!("  codesign OK: {expected_id_line}, Signature=adhoc");
        Ok(())
    }

    fn verify_mcp_runtime(app_dir: &Path, expected_version: &str) -> Result<(), String> {
        let mcp_bin = app_dir.join("Contents/MacOS").join(MCP_BINARY_NAME);
        let output = tool_command(&mcp_bin)
            .arg("--version")
            .output()
            .map_err(|error| format!("cannot run `{}` --version: {error}", mcp_bin.display()))?;
        if !output.status.success() {
            return Err(format!(
                "`nomayeah-mcp --version` failed ({}): {}",
                output.status,
                String::from_utf8_lossy(&output.stderr).trim()
            ));
        }
        let stdout = String::from_utf8_lossy(&output.stdout).trim().to_owned();
        let expected_line = format!("{MCP_BINARY_NAME} {expected_version}");
        if stdout != expected_line {
            return Err(format!(
                "`nomayeah-mcp --version` mismatch: expected `{expected_line}`, got `{stdout}`"
            ));
        }
        eprintln!("  mcp --version OK: {stdout}");

        let probe = installer_smoke::probe_mcp_stdio_initialize_process(&mcp_bin)?;
        if probe.exit_code != 0 {
            return Err(format!(
                "MCP stdio server exited with non-zero code {} after EOF",
                probe.exit_code
            ));
        }
        if !probe.has_tools_capability {
            return Err(
                "MCP stdio initialize response did not advertise `capabilities.tools`".to_owned(),
            );
        }
        if probe.server_version.as_deref() != Some(expected_version) {
            return Err(format!(
                "MCP stdio serverInfo.version mismatch: expected `{expected_version}`, got {:?}",
                probe.server_version
            ));
        }
        eprintln!(
            "  mcp stdio initialize OK: server={:?} version={:?} tools=true",
            probe.server_name, probe.server_version
        );
        Ok(())
    }

    fn generate_app_icon_icns(
        source_png: &Path,
        output_icns: &Path,
        staging_dir: &Path,
    ) -> Result<(), String> {
        fs_safety::validate_regular_file(source_png, "source icon PNG", true)?;
        let iconset_dir = staging_dir.join("AppIcon.iconset");
        fs::create_dir_all(&iconset_dir).map_err(|error| {
            format!(
                "cannot create iconset directory ({}): {error}",
                iconset_dir.display()
            )
        })?;
        let src_str = source_png
            .to_str()
            .ok_or_else(|| format!("non-UTF-8 icon path: {}", source_png.display()))?;
        for (file_name, px) in ICONSET_SIZES {
            let out = iconset_dir.join(file_name);
            let out_str = out.to_str().ok_or("non-UTF-8 iconset file path")?;
            let px_str = px.to_string();
            run_checked("sips", &["-z", &px_str, &px_str, src_str, "--out", out_str])?;
        }
        let iconset_str = iconset_dir.to_str().ok_or("non-UTF-8 iconset path")?;
        let icns_str = output_icns.to_str().ok_or("non-UTF-8 icns path")?;
        run_checked("iconutil", &["-c", "icns", iconset_str, "-o", icns_str])?;

        let bytes = fs::read(output_icns)
            .map_err(|error| format!("cannot read generated AppIcon.icns: {error}"))?;
        if bytes.len() < 8 || &bytes[0..4] != ICNS_MAGIC {
            return Err(format!(
                "generated AppIcon.icns is invalid ({} bytes): {}",
                bytes.len(),
                output_icns.display()
            ));
        }
        Ok(())
    }

    fn set_executable(path: &Path) -> Result<(), String> {
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).map_err(|error| {
            format!(
                "cannot set executable permissions on {}: {error}",
                path.display()
            )
        })
    }

    fn ensure_clean_output_dir(dir: &Path) -> Result<(), String> {
        let absolute = std::path::absolute(dir).map_err(|error| {
            format!(
                "macOS bundle output path cannot be resolved ({}): {error}",
                dir.display()
            )
        })?;
        let mut existing: Vec<&Path> = absolute
            .ancestors()
            .filter(|a| fs::symlink_metadata(a).is_ok())
            .collect();
        existing.reverse();
        for ancestor in existing {
            let meta = fs::symlink_metadata(ancestor).map_err(|error| {
                format!(
                    "cannot inspect macOS bundle output ancestor ({}): {error}",
                    ancestor.display()
                )
            })?;
            if fs_safety::is_untrusted_link_like(ancestor, &meta) {
                return Err(format!(
                    "macOS bundle output path contains a symlink: {}",
                    ancestor.display()
                ));
            }
        }
        fs::create_dir_all(&absolute).map_err(|error| {
            format!(
                "cannot create macOS bundle output directory ({}): {error}",
                absolute.display()
            )
        })?;
        fs_safety::validate_directory(&absolute, "macOS bundle output directory")?;
        Ok(())
    }

    fn run_checked(program: &str, args: &[&str]) -> Result<(), String> {
        let output = tool_command(program)
            .args(args)
            .output()
            .map_err(|error| format!("cannot start `{program}`: {error}"))?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
            let stdout = String::from_utf8_lossy(&output.stdout).trim().to_owned();
            let detail = if !stderr.is_empty() { stderr } else { stdout };
            return Err(format!(
                "`{program} {}` failed ({}): {detail}",
                args.join(" "),
                output.status
            ));
        }
        Ok(())
    }

    fn run_captured(program: &str, args: &[&str]) -> Result<String, String> {
        let output = tool_command(program)
            .args(args)
            .output()
            .map_err(|error| format!("cannot start `{program}`: {error}"))?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
            return Err(format!(
                "`{program} {}` failed ({}): {stderr}",
                args.join(" "),
                output.status
            ));
        }
        String::from_utf8(output.stdout)
            .map_err(|error| format!("`{program}` output was not valid UTF-8: {error}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::release::contract::sha256_hex;
    use tempfile::TempDir;

    fn sample_contract() -> PackagerContract {
        PackagerContract {
            package_name: "wav-silence-normalizer".to_owned(),
            version: "1.5.0".to_owned(),
            product_name: "NomaYeah".to_owned(),
            identifier: "io.github.nayuengin.nomayeah".to_owned(),
            main_binary_name: MAIN_BINARY_NAME.to_owned(),
            companion_binaries: vec![MCP_BINARY_NAME.to_owned()],
        }
    }

    fn write_synthetic_app_bundle(dir: &Path, contract: &PackagerContract) -> PathBuf {
        let app = dir.join(MACOS_APP_BUNDLE_DIR);
        let contents = app.join("Contents");
        let macos = contents.join("MacOS");
        let resources = contents.join("Resources");
        let sig = contents.join("_CodeSignature");
        fs::create_dir_all(&macos).unwrap();
        fs::create_dir_all(&resources).unwrap();
        fs::create_dir_all(&sig).unwrap();

        fs::write(macos.join(&contract.main_binary_name), b"macho-gui").unwrap();
        fs::write(macos.join(MCP_BINARY_NAME), b"macho-mcp").unwrap();
        fs::write(
            contents.join("Info.plist"),
            render_info_plist(contract, MACOS_MIN_SYSTEM_VERSION, DEFAULT_COPYRIGHT),
        )
        .unwrap();
        fs::write(
            resources.join("AppIcon.icns"),
            b"icns\x00\x00\x00\x10payload!",
        )
        .unwrap();
        fs::write(sig.join("CodeResources"), b"<plist/>").unwrap();
        for (_, target_rel) in MACOS_LEGAL_RESOURCES {
            let path = resources.join(target_rel);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, b"legal text").unwrap();
        }
        app
    }

    #[test]
    fn renders_valid_info_plist_with_escaped_metadata() {
        let mut contract = sample_contract();
        contract.product_name = "NomaYeah & Friends".to_owned();
        let plist = render_info_plist(&contract, "12.0", "Copyright (c) 2026 nayuengin");
        assert!(plist.contains("<string>NomaYeah &amp; Friends</string>"));
        assert!(plist.contains(
            "<key>CFBundleIdentifier</key>\n\t<string>io.github.nayuengin.nomayeah</string>"
        ));
        assert!(plist.contains("<key>CFBundleExecutable</key>\n\t<string>nomayeah</string>"));
        assert!(plist.contains("<key>CFBundleShortVersionString</key>\n\t<string>1.5.0</string>"));
        assert!(plist.contains("<key>LSMinimumSystemVersion</key>\n\t<string>12.0</string>"));
        assert!(plist.contains("<key>NSHighResolutionCapable</key>\n\t<true/>"));
    }

    #[test]
    fn deterministic_zip_and_structure_verifier_pass_and_reject_defects() {
        let temp = TempDir::new().unwrap();
        let contract = sample_contract();
        let app = write_synthetic_app_bundle(temp.path(), &contract);

        let zip1 = temp.path().join("NomaYeah_1.5.0_macos-arm64.zip");
        let zip2 = temp.path().join("NomaYeah_1.5.0_macos-arm64-2.zip");
        zip_app_bundle_deterministically(&app, &zip1).unwrap();
        zip_app_bundle_deterministically(&app, &zip2).unwrap();

        assert_eq!(sha256_hex(&zip1).unwrap(), sha256_hex(&zip2).unwrap());
        verify_zip_structure(&zip1, &contract.identifier, &contract.version).unwrap();

        // Version mismatch must fail.
        let err = verify_zip_structure(&zip1, &contract.identifier, "1.6.0").unwrap_err();
        assert!(err.contains("CFBundleShortVersionString"), "{err}");

        // Missing legal resource must fail.
        fs::remove_file(app.join("Contents/Resources/legal/MACOS_RELINK.md")).unwrap();
        let bad_legal = temp.path().join("bad-legal.zip");
        zip_app_bundle_deterministically(&app, &bad_legal).unwrap();
        let err = verify_zip_structure(&bad_legal, &contract.identifier, "1.5.0").unwrap_err();
        assert!(err.contains("MACOS_RELINK.md"), "{err}");

        // Missing _CodeSignature/CodeResources must fail.
        fs::write(
            app.join("Contents/Resources/legal/MACOS_RELINK.md"),
            b"restored",
        )
        .unwrap();
        fs::remove_file(app.join("Contents/_CodeSignature/CodeResources")).unwrap();
        let unsigned = temp.path().join("unsigned.zip");
        zip_app_bundle_deterministically(&app, &unsigned).unwrap();
        let err = verify_zip_structure(&unsigned, &contract.identifier, "1.5.0").unwrap_err();
        assert!(err.contains("CodeResources"), "{err}");
    }

    #[test]
    fn parses_bundle_and_verify_cli_arguments() {
        let root = Path::new("D:/repo");
        let default = parse_bundle_args(&[], root).unwrap();
        assert_eq!(default.out_dir, root.join("target/dist/bundle/macos"));
        assert!(parse_bundle_args(&["--unknown"], root).is_err());

        let verify = parse_verify_args(&[
            "--zip",
            "NomaYeah_1.5.0_macos-arm64.zip",
            "--expected-version",
            "1.5.0",
        ])
        .unwrap();
        assert_eq!(verify.expected_version, "1.5.0");
        assert!(verify.zip_path.ends_with("NomaYeah_1.5.0_macos-arm64.zip"));
        assert!(parse_verify_args(&["--zip", "a.zip"]).is_err());
    }
}
