//! Integration tests for WinHub catalogues, WCP/archive installation and
//! container component injection, exercised only through public APIs.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use tdeck_core::archive::{
    extract_archive, install_wcp, parse_profile, translators_dir, vkd3d_dir, wcp_kind, WcpKind,
};
use tdeck_core::containers::create_container;
use tdeck_core::hub::{
    catalog_entries_to_releases, filter_catalog, parse_catalog, source_is_catalog, CatalogCategory,
    HubKind, HubSource,
};
use tdeck_core::inject::{
    inject_container_components, merge_overrides, ENV_D7VK, ENV_TRANSLATOR, ENV_VKD3D,
};
use tdeck_core::paths::DeckPaths;
use tdeck_core::WineArch;

fn write_file(path: &Path, bytes: &[u8]) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, bytes).unwrap();
}

fn test_tempdir() -> tempfile::TempDir {
    let prefix = std::env::var_os("PREFIX")
        .filter(|value| !value.is_empty())
        .or_else(|| std::env::var_os("TERMUX_PREFIX").filter(|value| !value.is_empty()))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/data/data/com.termux/files/usr"));
    let tmp = prefix.join("tmp");
    let _ = fs::create_dir_all(&tmp);
    tempfile::Builder::new()
        .prefix("tdeck-test-")
        .tempdir_in(&tmp)
        .unwrap()
}

fn program_available(program: &str) -> bool {
    Command::new(program).output().is_ok()
}

fn make_tar(work: &Path, tar_path: &Path) -> bool {
    let status = Command::new("tar")
        .arg("-cf")
        .arg(tar_path)
        .arg("-C")
        .arg(work)
        .arg(".")
        .status();
    matches!(status, Ok(status) if status.success())
}

fn compress_stream(program: &str, input: &Path, dest: &Path) -> bool {
    let Ok(file) = fs::File::create(dest) else {
        return false;
    };
    let status = Command::new(program)
        .args(["-q", "-f", "-c"])
        .arg(input)
        .stdout(Stdio::from(file))
        .status();
    matches!(status, Ok(status) if status.success())
}

fn make_archive(work: &Path, kind: &str, dest: &Path) -> bool {
    let tmp = dest.parent().unwrap().to_path_buf();
    fs::create_dir_all(&tmp).unwrap();
    match kind {
        "tar" => make_tar(work, dest),
        "zstd" => {
            let tar_path = tmp.join(format!(
                "{}.tar",
                dest.file_name().unwrap().to_string_lossy()
            ));
            make_tar(work, &tar_path) && compress_stream("zstd", &tar_path, dest)
        }
        "xz" => {
            let tar_path = tmp.join(format!(
                "{}.tar",
                dest.file_name().unwrap().to_string_lossy()
            ));
            make_tar(work, &tar_path) && compress_stream("xz", &tar_path, dest)
        }
        _ => false,
    }
}

fn deck_paths(tmp: &tempfile::TempDir) -> DeckPaths {
    let paths = DeckPaths::new(tmp.path().join("deck"));
    paths.ensure_layout().unwrap();
    paths
}

#[test]
fn contents_json_schema_parses() {
    let json = r#"[
        {"type":"DXVK","verName":"1.10.3","verCode":103,"remoteUrl":"https://example.test/dxvk-1.10.3.wcp"},
        {"type":"D7VK","verName":"1.0.0","verCode":"1","remoteUrl":"https://example.test/d7vk-1.0.0.wcp"},
        {"type":"VKD3D","verName":"2.13","verCode":213,"remoteUrl":"https://example.test/vkd3d-2.13.wcp"},
        {"type":"Box64","verName":"0.3.6","verCode":"36","remoteUrl":"https://example.test/box64-0.3.6.wcp"},
        {"type":"WOWBox64","verName":"0.3.6-wow","verCode":36,"remoteUrl":"https://example.test/wowbox64.wcp"},
        {"type":"FEXCore","verName":"2402","verCode":"2402","remoteUrl":"https://example.test/fexcore.wcp"},
        {"type":"Proton","verName":"9.0-1","verCode":901,"remoteUrl":"https://example.test/proton-9.0-1.wcp"},
        {"type":"Wine","verName":"9.0","verCode":900,"remoteUrl":"https://example.test/wine-9.0.wcp"},
        {"type":"Turnip","verName":"25.1.0","verCode":"2510","remoteUrl":"https://example.test/turnip-25.1.0.zip"},
        {"type":"Wine","verName":"skip-me","verCode":"0","remoteUrl":""}
    ]"#;
    let entries = parse_catalog(json).unwrap();
    assert_eq!(entries.len(), 9, "empty-url entries are skipped");

    let expected = [
        (
            "DXVK",
            "1.10.3",
            "103",
            "https://example.test/dxvk-1.10.3.wcp",
        ),
        ("D7VK", "1.0.0", "1", "https://example.test/d7vk-1.0.0.wcp"),
        (
            "VKD3D",
            "2.13",
            "213",
            "https://example.test/vkd3d-2.13.wcp",
        ),
        (
            "Box64",
            "0.3.6",
            "36",
            "https://example.test/box64-0.3.6.wcp",
        ),
        (
            "WOWBox64",
            "0.3.6-wow",
            "36",
            "https://example.test/wowbox64.wcp",
        ),
        (
            "FEXCore",
            "2402",
            "2402",
            "https://example.test/fexcore.wcp",
        ),
        (
            "Proton",
            "9.0-1",
            "901",
            "https://example.test/proton-9.0-1.wcp",
        ),
        ("Wine", "9.0", "900", "https://example.test/wine-9.0.wcp"),
        (
            "Turnip",
            "25.1.0",
            "2510",
            "https://example.test/turnip-25.1.0.zip",
        ),
    ];
    for (entry, (kind, name, code, url)) in entries.iter().zip(expected) {
        assert_eq!(entry.content_type, kind);
        assert_eq!(entry.name, name);
        assert_eq!(
            entry.version_code, code,
            "numeric and string verCode tolerated"
        );
        assert_eq!(entry.url, url);
    }

    // A plain `pack.json` array uses the same shape.
    let pack = r#"[
        {"type":"DXVK","verName":"2.4.1","verCode":241,"remoteUrl":"https://example.test/dxvk-2.4.1.wcp"},
        {"type":"Proton","verName":"9.0","verCode":"9","remoteUrl":"https://example.test/proton.wcp"}
    ]"#;
    let pack_entries = parse_catalog(pack).unwrap();
    assert_eq!(pack_entries.len(), 2);
    assert_eq!(pack_entries[1].content_type, "Proton");

    // Wrapped documents, including `{"contents":[...]}`.
    let wrapped = r#"{"contents":[
        {"type":"DXVK","verName":"2.4.1","verCode":241,"remoteUrl":"https://example.test/dxvk-2.4.1.wcp"},
        {"type":"Turnip","verName":"25.1.0","verCode":"1","remoteUrl":"https://example.test/turnip.zip"}
    ]}"#;
    let wrapped_entries = parse_catalog(wrapped).unwrap();
    assert_eq!(wrapped_entries.len(), 2);
    assert_eq!(wrapped_entries[0].content_type, "DXVK");
    assert_eq!(wrapped_entries[1].content_type, "Turnip");

    let pack_wrapped = r#"{"pack":[
        {"type":"Wine","verName":"9.0","verCode":900,"remoteUrl":"https://example.test/wine.wcp"}
    ]}"#;
    assert_eq!(parse_catalog(pack_wrapped).unwrap().len(), 1);

    assert!(parse_catalog("{ not valid json").is_err());
    assert!(parse_catalog(r#"{"unrelated":[]}"#).is_err());
    assert!(parse_catalog(r#""just a string""#).is_err());
}

#[test]
fn catalog_filter_by_category_and_query() {
    assert!(CatalogCategory::All.matches_type("DXVK"));
    assert!(CatalogCategory::All.matches_type("anything"));

    assert!(CatalogCategory::GpuDrivers.matches_type("Turnip"));
    assert!(CatalogCategory::GpuDrivers.matches_type("GPU"));
    assert!(CatalogCategory::Dxvk.matches_type("DXVK"));
    assert!(CatalogCategory::D7vk.matches_type("D7VK"));
    assert!(CatalogCategory::Vkd3d.matches_type("VKD3D"));
    assert!(CatalogCategory::Box64.matches_type("Box64"));
    assert!(CatalogCategory::WowBox64.matches_type("WOWBox64"));
    assert!(CatalogCategory::FexCore.matches_type("FEXCore"));
    assert!(CatalogCategory::Wine.matches_type("Wine"));
    assert!(CatalogCategory::Proton.matches_type("Proton"));

    assert!(!CatalogCategory::Dxvk.matches_type("D7VK"));
    assert!(!CatalogCategory::D7vk.matches_type("DXVK"));
    assert!(!CatalogCategory::Wine.matches_type("Proton"));
    assert!(!CatalogCategory::Box64.matches_type("WOWBox64"));
    assert_eq!(CatalogCategory::ALL.len(), 10);
    assert!(CatalogCategory::ALL.contains(&CatalogCategory::GpuDrivers));
    assert!(CatalogCategory::ALL.contains(&CatalogCategory::Proton));

    let entries = parse_catalog(
        r#"[
            {"type":"DXVK","verName":"DXVK 2.4.1","verCode":241,"remoteUrl":"https://e/a.wcp"},
            {"type":"DXVK","verName":"DXVK 1.10.3","verCode":110,"remoteUrl":"https://e/b.wcp"},
            {"type":"Turnip","verName":"Turnip Mesa 25.1","verCode":251,"remoteUrl":"https://e/c.zip"},
            {"type":"Wine","verName":"Wine 9.0","verCode":900,"remoteUrl":"https://e/d.wcp"}
        ]"#,
    )
    .unwrap();

    let dxvk = filter_catalog(&entries, CatalogCategory::Dxvk, "");
    assert_eq!(dxvk.len(), 2);
    assert!(dxvk.iter().all(|entry| entry.content_type == "DXVK"));

    let gpu = filter_catalog(&entries, CatalogCategory::GpuDrivers, "");
    assert_eq!(gpu.len(), 1);
    assert_eq!(gpu[0].name, "Turnip Mesa 25.1");

    let by_name = filter_catalog(&entries, CatalogCategory::Dxvk, "dxvk 1.10");
    assert_eq!(by_name.len(), 1);
    assert_eq!(by_name[0].name, "DXVK 1.10.3");

    let by_case = filter_catalog(&entries, CatalogCategory::All, "MESA");
    assert_eq!(by_case.len(), 1);
    assert_eq!(by_case[0].content_type, "Turnip");

    let combined = filter_catalog(&entries, CatalogCategory::Dxvk, "turnip");
    assert!(combined.is_empty(), "category and query both constrain");

    assert!(filter_catalog(&entries, CatalogCategory::Proton, "").is_empty());
}

#[test]
fn catalog_entries_convert_to_releases() {
    let entries = parse_catalog(
        r#"[
            {"type":"DXVK","verName":"DXVK 2.4.1","verCode":241,"remoteUrl":"https://example.test/files/dxvk-2.4.1.wcp?download=1"},
            {"type":"Turnip","verName":"Turnip 25.1","verCode":251,"remoteUrl":"https://example.test/turnip-25.1.zip"}
        ]"#,
    )
    .unwrap();

    let releases = catalog_entries_to_releases(&entries);
    assert_eq!(releases.len(), 2);
    for (release, entry) in releases.iter().zip(&entries) {
        assert_eq!(release.tag, entry.name);
        assert_eq!(release.assets.len(), 1);
        assert_eq!(release.assets[0].url, entry.url);
    }
    assert_eq!(releases[0].assets[0].name, "dxvk-2.4.1.wcp");
    assert_eq!(releases[1].assets[0].name, "turnip-25.1.zip");
}

#[test]
fn catalog_source_detection() {
    let contents = HubSource {
        name: "winlator-contents".to_string(),
        kind: HubKind::Dxvk,
        repo: None,
        url: Some("https://raw.githubusercontent.com/x/y/main/contents.json".to_string()),
        asset: None,
        description: None,
    };
    assert!(source_is_catalog(&contents));

    let direct_zip = HubSource {
        name: "direct-zip".to_string(),
        kind: HubKind::Driver,
        repo: None,
        url: Some("https://example.test/turnip-25.1.zip".to_string()),
        asset: None,
        description: None,
    };
    assert!(!source_is_catalog(&direct_zip));

    let direct_wcp = HubSource {
        name: "direct-wcp".to_string(),
        kind: HubKind::Dxvk,
        repo: None,
        url: Some("https://example.test/dxvk-2.4.1.wcp".to_string()),
        asset: None,
        description: None,
    };
    assert!(!source_is_catalog(&direct_wcp));
}

#[test]
fn wcp_profile_types_map() {
    assert_eq!(wcp_kind("DXVK"), WcpKind::Dxvk);
    assert_eq!(wcp_kind("dxvk"), WcpKind::Dxvk);
    assert_eq!(wcp_kind("D7VK"), WcpKind::D7vk);
    assert_eq!(wcp_kind("VKD3D"), WcpKind::Vkd3d);
    assert_eq!(wcp_kind("Box64"), WcpKind::Box64);
    assert_eq!(wcp_kind("WOWBox64"), WcpKind::WowBox64);
    assert_eq!(wcp_kind("FEXCore"), WcpKind::FexCore);
    assert_eq!(wcp_kind("Wine"), WcpKind::Wine);
    assert_eq!(wcp_kind("Proton"), WcpKind::Proton);
    assert_eq!(wcp_kind("Turnip"), WcpKind::Driver);
    assert_eq!(wcp_kind("GPU"), WcpKind::Driver);
    assert_eq!(wcp_kind("something-unknown"), WcpKind::Other);
    assert_eq!(wcp_kind(""), WcpKind::Other);

    let profile = parse_profile(
        r#"{
            "type": "DXVK",
            "versionName": "DXVK 1.10.3",
            "versionCode": 1103,
            "description": "Direct3D translation",
            "files": [
                {"source": "system32/d3d11.dll", "target": "${system32}/d3d11.dll"},
                {"source": "syswow64/d3d11.dll", "target": "${syswow64}/d3d11.dll"}
            ]
        }"#,
    )
    .unwrap();
    assert_eq!(profile.content_type.as_deref(), Some("DXVK"));
    assert_eq!(profile.version_name.as_deref(), Some("DXVK 1.10.3"));
    assert_eq!(
        profile
            .version_code
            .as_ref()
            .and_then(|value| value.as_i64()),
        Some(1103)
    );
    assert_eq!(profile.description.as_deref(), Some("Direct3D translation"));
    assert_eq!(profile.files.len(), 2);
    assert_eq!(profile.files[0].source, "system32/d3d11.dll");
    assert_eq!(profile.files[0].target, "${system32}/d3d11.dll");
    assert_eq!(profile.files[1].target, "${syswow64}/d3d11.dll");

    let aliases =
        parse_profile(r#"{"type":"Box64","verName":"Box64 0.3.6","verCode":"36","files":[]}"#)
            .unwrap();
    assert_eq!(aliases.content_type.as_deref(), Some("Box64"));
    assert_eq!(aliases.version_name.as_deref(), Some("Box64 0.3.6"));
    assert_eq!(
        aliases
            .version_code
            .as_ref()
            .and_then(|value| value.as_str()),
        Some("36")
    );

    assert!(parse_profile("{ nope").is_err());
}

#[test]
fn extracts_wcp_xz_and_zstd_and_installs() {
    if !program_available("tar") || !program_available("zstd") || !program_available("xz") {
        return;
    }

    let tmp = test_tempdir();
    let paths = deck_paths(&tmp);
    let fixtures = tmp.path().join("fixtures");

    // --- DXVK: tar+zstd as `.wcp`, and tar+xz as `.wcp.xz` ---
    let dxvk_work = fixtures.join("dxvk-src");
    write_file(
        &dxvk_work.join("profile.json"),
        br#"{
            "type": "DXVK",
            "versionName": "1.10.3",
            "versionCode": 1103,
            "files": [
                {"source": "system32/d3d11.dll", "target": "${system32}/d3d11.dll"},
                {"source": "syswow64/d3d11.dll", "target": "${syswow64}/d3d11.dll"}
            ]
        }"#,
    );
    write_file(&dxvk_work.join("system32/d3d11.dll"), b"dxvk-x64");
    write_file(&dxvk_work.join("syswow64/d3d11.dll"), b"dxvk-x32");

    let wcp_dir = fixtures.join("archives");
    fs::create_dir_all(&wcp_dir).unwrap();
    let wcp_zstd = wcp_dir.join("dxvk-1.10.3.wcp");
    let wcp_xz = wcp_dir.join("dxvk-1.10.3.wcp.xz");
    assert!(make_archive(&dxvk_work, "zstd", &wcp_zstd));
    assert!(make_archive(&dxvk_work, "xz", &wcp_xz));

    let extract_zstd = tmp.path().join("extract-zstd");
    extract_archive(&wcp_zstd, &extract_zstd).unwrap();
    assert!(extract_zstd.join("profile.json").is_file());
    assert_eq!(
        fs::read(extract_zstd.join("system32/d3d11.dll")).unwrap(),
        b"dxvk-x64"
    );
    assert_eq!(
        fs::read(extract_zstd.join("syswow64/d3d11.dll")).unwrap(),
        b"dxvk-x32"
    );

    let extract_xz = tmp.path().join("extract-xz");
    extract_archive(&wcp_xz, &extract_xz).unwrap();
    assert!(extract_xz.join("profile.json").is_file());
    assert_eq!(
        fs::read(extract_xz.join("system32/d3d11.dll")).unwrap(),
        b"dxvk-x64"
    );
    assert_eq!(
        fs::read(extract_xz.join("syswow64/d3d11.dll")).unwrap(),
        b"dxvk-x32"
    );

    let installed = install_wcp(&paths, &wcp_zstd, Some("dxvk-wcp"), None, &mut |_| {}).unwrap();
    assert_eq!(installed.kind, HubKind::Dxvk);
    assert_eq!(installed.name, "dxvk-wcp");
    let dxvk_dest = paths.dxvk_dir().join("dxvk-wcp");
    assert_eq!(installed.path, dxvk_dest);
    assert!(dxvk_dest.join("x64/d3d11.dll").is_file());
    assert!(dxvk_dest.join("x32/d3d11.dll").is_file());
    let profile = tdeck_core::dxvk::load_dxvk(&paths.dxvk_dir(), "dxvk-wcp").unwrap();
    assert!(profile.x64_dir.unwrap().ends_with("x64"));
    assert!(profile.x32_dir.unwrap().ends_with("x32"));

    // The `.wcp.xz` archive installs the same layout too.
    let installed_xz =
        install_wcp(&paths, &wcp_xz, Some("dxvk-wcp-xz"), None, &mut |_| {}).unwrap();
    assert_eq!(installed_xz.kind, HubKind::Dxvk);
    assert!(paths.dxvk_dir().join("dxvk-wcp-xz/x64/d3d11.dll").is_file());
    assert!(paths.dxvk_dir().join("dxvk-wcp-xz/x32/d3d11.dll").is_file());

    // --- VKD3D: installed under <root>/vkd3d/<name>/ ---
    let vkd3d_work = fixtures.join("vkd3d-src");
    write_file(
        &vkd3d_work.join("profile.json"),
        br#"{"type":"VKD3D","versionName":"VKD3D Proton 2.13","versionCode":213}"#,
    );
    write_file(&vkd3d_work.join("system32/d3d12.dll"), b"vkd3d-64");
    write_file(&vkd3d_work.join("syswow64/d3d12core.dll"), b"vkd3dcore-32");
    let vkd3d_wcp = wcp_dir.join("vkd3d-2.13.wcp.xz");
    assert!(make_archive(&vkd3d_work, "xz", &vkd3d_wcp));
    let installed = install_wcp(&paths, &vkd3d_wcp, Some("vkd3d-wcp"), None, &mut |_| {}).unwrap();
    assert_eq!(installed.name, "vkd3d-wcp");
    let expected_vkd3d = vkd3d_dir(&paths).join("vkd3d-wcp");
    assert_eq!(installed.path, expected_vkd3d);
    assert!(expected_vkd3d.join("system32/d3d12.dll").is_file());
    assert!(expected_vkd3d.join("syswow64/d3d12core.dll").is_file());

    // --- FEXCore: installed under <root>/translators/<name>/ ---
    let fex_work = fixtures.join("fex-src");
    write_file(
        &fex_work.join("profile.json"),
        br#"{"type":"FEXCore","versionName":"FEXCore 2402","versionCode":2402}"#,
    );
    write_file(&fex_work.join("system32/libwow64fex.dll"), b"fex-dll");
    write_file(&fex_work.join("aarch64-unix/libwow64fex.so"), b"fex-so");
    let fex_wcp = wcp_dir.join("fexcore-2402.wcp");
    assert!(make_archive(&fex_work, "zstd", &fex_wcp));
    let installed = install_wcp(&paths, &fex_wcp, Some("fex-wcp"), None, &mut |_| {}).unwrap();
    assert_eq!(installed.name, "fex-wcp");
    let expected_fex = translators_dir(&paths).join("fex-wcp");
    assert_eq!(installed.path, expected_fex);
    assert!(expected_fex.join("system32/libwow64fex.dll").is_file());
    assert!(expected_fex.join("aarch64-unix/libwow64fex.so").is_file());

    // --- Raw uncompressed tar also extracts and installs ---
    let plain_work = fixtures.join("plain-src");
    write_file(
        &plain_work.join("profile.json"),
        br#"{"type":"DXVK","versionName":"DXVK plain"}"#,
    );
    write_file(&plain_work.join("system32/d3d11.dll"), b"plain-64");
    write_file(&plain_work.join("syswow64/d3d11.dll"), b"plain-32");
    let plain_tar = wcp_dir.join("dxvk-plain.tar");
    assert!(make_archive(&plain_work, "tar", &plain_tar));
    let extract_plain = tmp.path().join("extract-plain");
    extract_archive(&plain_tar, &extract_plain).unwrap();
    assert!(extract_plain.join("profile.json").is_file());
    assert_eq!(
        fs::read(extract_plain.join("system32/d3d11.dll")).unwrap(),
        b"plain-64"
    );
    let installed = install_wcp(&paths, &plain_tar, Some("dxvk-plain"), None, &mut |_| {}).unwrap();
    assert!(paths.dxvk_dir().join("dxvk-plain/x64/d3d11.dll").is_file());
    assert!(paths.dxvk_dir().join("dxvk-plain/x32/d3d11.dll").is_file());
    assert_eq!(installed.name, "dxvk-plain");
}

#[test]
fn install_driver_zip_from_archive() {
    if !program_available("unzip") {
        return;
    }
    let use_zip_cmd = program_available("zip");
    let use_python = program_available("python3");
    if !use_zip_cmd && !use_python {
        return;
    }

    let tmp = test_tempdir();
    let paths = deck_paths(&tmp);
    let work = tmp.path().join("driver-src");
    write_file(
        &work.join("meta.json"),
        br#"{"schemaVersion":1,"libraryName":"vulkan.test.so"}"#,
    );
    write_file(&work.join("vulkan.test.so"), b"\x7fELFdriver-bytes");

    let archive: PathBuf = tmp.path().join("test-driver.adpkg");
    let created = if use_zip_cmd {
        Command::new("zip")
            .arg("-qr")
            .arg(&archive)
            .arg(".")
            .current_dir(&work)
            .status()
            .map(|status| status.success())
            .unwrap_or(false)
    } else {
        let script = "import os, sys, zipfile\n\
            root, dest = sys.argv[1], sys.argv[2]\n\
            with zipfile.ZipFile(dest, 'w') as z:\n\
            \x20   for base, _, files in os.walk(root):\n\
            \x20       for name in files:\n\
            \x20           full = os.path.join(base, name)\n\
            \x20           z.write(full, os.path.relpath(full, root))\n";
        Command::new("python3")
            .args(["-c", script])
            .arg(&work)
            .arg(&archive)
            .status()
            .map(|status| status.success())
            .unwrap_or(false)
    };
    if !created || !archive.is_file() {
        return;
    }

    let mut logs = Vec::new();
    let installed = install_wcp(
        &paths,
        &archive,
        Some("test-driver"),
        Some("Turnip"),
        &mut |line| logs.push(line.to_string()),
    )
    .unwrap();
    assert_eq!(installed.kind, HubKind::Driver);
    assert_eq!(installed.name, "test-driver");
    let driver_dir = paths.drivers_dir().join("test-driver");
    assert_eq!(installed.path, driver_dir);
    assert!(driver_dir.join("lib/vulkan.test.so").is_file());
    assert!(driver_dir.join("icd.json").is_file());
    assert_eq!(
        fs::read(driver_dir.join("lib/vulkan.test.so")).unwrap(),
        b"\x7fELFdriver-bytes"
    );
    assert!(logs.iter().any(|line| line.contains("test-driver")));
}

#[test]
fn injects_vkd3d_d7vk_translator_dlls() {
    let tmp = test_tempdir();
    let paths = deck_paths(&tmp);
    let container = create_container(&paths, "probe", WineArch::Win64).unwrap();

    write_file(&vkd3d_dir(&paths).join("vk1/system32/d3d12.dll"), b"vk64");
    write_file(
        &vkd3d_dir(&paths).join("vk1/syswow64/d3d12core.dll"),
        b"vkcore32",
    );
    write_file(&paths.dxvk_dir().join("d7/system32/ddraw.dll"), b"d7vk64");
    let translator = translators_dir(&paths).join("wow");
    write_file(&translator.join("profile.json"), br#"{"type":"WOWBox64"}"#);
    write_file(&translator.join("system32/wowbox64.dll"), b"wow64");

    let env = BTreeMap::from([
        (ENV_VKD3D.to_string(), "vk1".to_string()),
        (ENV_D7VK.to_string(), "d7".to_string()),
        (ENV_TRANSLATOR.to_string(), "wowbox64".to_string()),
    ]);
    let mut logs = Vec::new();
    let report = inject_container_components(&paths, &container, &env, &mut |line| {
        logs.push(line.to_string())
    })
    .unwrap();

    // VKD3D: system32 DLL lands in system32, syswow64 DLL in syswow64.
    let system32 = container.path.join("drive_c/windows/system32");
    let syswow64 = container.path.join("drive_c/windows/syswow64");
    assert!(system32.join("d3d12.dll").is_file());
    assert!(syswow64.join("d3d12core.dll").is_file());
    assert_eq!(
        fs::read(system32.join("d3d12.dll")).unwrap(),
        b"vk64".to_vec()
    );

    // D7VK.
    assert!(system32.join("ddraw.dll").is_file());
    assert_eq!(
        fs::read(system32.join("ddraw.dll")).unwrap(),
        b"d7vk64".to_vec()
    );

    // WOWBox64 translator DLL.
    assert!(system32.join("wowbox64.dll").is_file());
    assert_eq!(
        fs::read(system32.join("wowbox64.dll")).unwrap(),
        b"wow64".to_vec()
    );
    assert!(!logs.is_empty(), "injection logs progress");

    // Overrides required for VKD3D and D7VK.
    assert!(
        report.overrides.iter().any(|value| value == "d3d12=n,b"),
        "expected d3d12 override in {:?}",
        report.overrides
    );
    assert!(
        report.overrides.iter().any(|value| value == "ddraw=n,b"),
        "expected ddraw override in {:?}",
        report.overrides
    );

    // merge_overrides preserves existing entries and de-duplicates.
    let mut merged = BTreeMap::from([(
        "WINEDLLOVERRIDES".to_string(),
        "d3d11=n,b;ddraw=n,b".to_string(),
    )]);
    let mut additions = report.overrides.clone();
    additions.push("d3d12=n,b".to_string());
    merge_overrides(&mut merged, &additions);
    let value = &merged["WINEDLLOVERRIDES"];
    let parts: Vec<&str> = value.split(';').collect();
    assert_eq!(
        parts.iter().filter(|part| **part == "ddraw=n,b").count(),
        1,
        "existing override must not duplicate: {value}"
    );
    assert_eq!(
        parts.iter().filter(|part| **part == "d3d12=n,b").count(),
        1,
        "new override must not duplicate: {value}"
    );
    assert!(parts.contains(&"d3d11=n,b"));
    assert!(parts.contains(&"ddraw=n,b"));
    assert!(parts.contains(&"d3d12=n,b"));

    // Missing components return Err.
    let missing_vkd3d = BTreeMap::from([(ENV_VKD3D.to_string(), "ghost".to_string())]);
    assert!(inject_container_components(&paths, &container, &missing_vkd3d, &mut |_| {}).is_err());
    let missing_d7vk = BTreeMap::from([(ENV_D7VK.to_string(), "ghost".to_string())]);
    assert!(inject_container_components(&paths, &container, &missing_d7vk, &mut |_| {}).is_err());
    let missing_translator = BTreeMap::from([(ENV_TRANSLATOR.to_string(), "ghost".to_string())]);
    assert!(
        inject_container_components(&paths, &container, &missing_translator, &mut |_| {}).is_err()
    );
}
