//! Integration tests for Wine/Proton runner detection and launch-plan
//! behaviour, exercised only through public APIs.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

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

use tdeck_core::archive::translators_dir;
use tdeck_core::containers::{create_container, set_container_env};
use tdeck_core::env;
use tdeck_core::inject::{inject_container_components, ENV_TRANSLATOR};
use tdeck_core::paths::{prefix_dir, DeckPaths};
use tdeck_core::runners::{self, elf_interpreter, BinaryArch};
use tdeck_core::session::{SessionInfo, SessionMode};
use tdeck_core::{
    plan_container_launch_with, ContainerLaunchOptions, ContainerTool, WineArch,
};

fn write_elf(path: &Path, machine: u16) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    let mut header = [0u8; 20];
    header[..4].copy_from_slice(b"\x7fELF");
    header[18..20].copy_from_slice(&machine.to_le_bytes());
    fs::write(path, header).unwrap();
}

fn write_elf_with_interp(path: &Path, machine: u16, interpreter: &str) {
    let interp = interpreter.as_bytes();
    let header_len: u64 = 64;
    let ph_len: u16 = 56;
    let phoff: u64 = header_len;
    let data_offset: u64 = header_len + ph_len as u64;
    let mut bytes = vec![0u8; data_offset as usize];
    bytes[..4].copy_from_slice(b"\x7fELF");
    bytes[4] = 2; // ELF64
    bytes[5] = 1; // little-endian
    bytes[6] = 1; // version
    bytes[16..18].copy_from_slice(&2u16.to_le_bytes()); // ET_EXEC
    bytes[18..20].copy_from_slice(&machine.to_le_bytes());
    bytes[20..24].copy_from_slice(&1u32.to_le_bytes());
    bytes[32..40].copy_from_slice(&phoff.to_le_bytes());
    bytes[52..54].copy_from_slice(&64u16.to_le_bytes());
    bytes[54..56].copy_from_slice(&ph_len.to_le_bytes());
    bytes[56..58].copy_from_slice(&1u16.to_le_bytes());
    // Program header: PT_INTERP.
    let p = phoff as usize;
    bytes[p..p + 4].copy_from_slice(&3u32.to_le_bytes());
    bytes[p + 4..p + 8].copy_from_slice(&4u32.to_le_bytes());
    bytes[p + 8..p + 16].copy_from_slice(&data_offset.to_le_bytes());
    let filesz = (interp.len() + 1) as u64;
    bytes[p + 32..p + 40].copy_from_slice(&filesz.to_le_bytes());
    bytes[p + 40..p + 48].copy_from_slice(&filesz.to_le_bytes());
    bytes[p + 48..p + 56].copy_from_slice(&1u64.to_le_bytes());
    bytes.extend_from_slice(interp);
    bytes.push(0);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, bytes).unwrap();
}

fn write_file(path: &Path, bytes: &[u8]) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, bytes).unwrap();
}

fn x11_session(tmp: &Path) -> SessionInfo {
    SessionInfo {
        mode: SessionMode::X11,
        runtime_dir: tmp.join("run"),
        wayland_socket: None,
        x11_socket: None,
        display: Some(":0".to_string()),
    }
}

#[test]
fn proton_files_and_dist_layouts_resolve() {
    let tmp = test_tempdir();
    let paths = DeckPaths::new(tmp.path().join("deck"));
    paths.ensure_layout().unwrap();

    let files_dir = paths.runners_dir().join("p-files");
    write_elf(&files_dir.join("files/bin/wine"), 0xB7);
    write_elf(&files_dir.join("files/bin/wineserver"), 0xB7);

    let dist_dir = paths.runners_dir().join("p-dist");
    write_elf(&dist_dir.join("dist/bin/wine"), 0xB7);
    write_elf(&dist_dir.join("dist/bin/wineserver"), 0xB7);

    let bin_dir = paths.runners_dir().join("p-bin");
    write_elf(&bin_dir.join("bin/wine"), 0xB7);
    write_elf(&bin_dir.join("bin/wineserver"), 0xB7);

    let files = runners::resolve(&paths, "p-files").unwrap();
    assert_eq!(files.wine, files_dir.join("files/bin/wine"));
    assert_eq!(files.arch, Some(BinaryArch::Aarch64));
    assert!(files.label.contains("p-files"), "label: {}", files.label);
    assert_eq!(
        files.wineserver.as_deref(),
        Some(files_dir.join("files/bin/wineserver").as_path())
    );

    let dist = runners::resolve(&paths, "p-dist").unwrap();
    assert_eq!(dist.wine, dist_dir.join("dist/bin/wine"));
    assert_eq!(dist.arch, Some(BinaryArch::Aarch64));
    assert!(dist.label.contains("p-dist"), "label: {}", dist.label);
    assert_eq!(
        dist.wineserver.as_deref(),
        Some(dist_dir.join("dist/bin/wineserver").as_path())
    );
    assert!(!dist_dir.join("bin/wine").exists());
    assert!(!dist_dir.join("files/bin/wine").exists());

    let bin = runners::resolve(&paths, "p-bin").unwrap();
    assert_eq!(bin.wine, bin_dir.join("bin/wine"));
    assert_eq!(bin.arch, Some(BinaryArch::Aarch64));
    assert!(bin.label.contains("p-bin"), "label: {}", bin.label);
    assert_eq!(
        bin.wineserver.as_deref(),
        Some(bin_dir.join("bin/wineserver").as_path())
    );

    let info = runners::scan_runner_info(&paths);
    let names: Vec<&str> = info.iter().map(|runner| runner.name.as_str()).collect();
    for name in ["p-files", "p-dist", "p-bin"] {
        assert!(names.contains(&name), "missing {name} in {names:?}");
        let entry = info.iter().find(|runner| runner.name == name).unwrap();
        assert_eq!(entry.arch, Some(BinaryArch::Aarch64));
        assert!(entry.wineserver.is_some());
    }
}

#[test]
fn x86_64_runner_gets_box64_wrapper_and_aarch64_stays_direct() {
    let tmp = test_tempdir();
    let paths = DeckPaths::new(tmp.path().join("deck"));
    paths.ensure_layout().unwrap();

    let box64_dir = paths.runners_dir().join("box64-test/bin");
    write_elf(&box64_dir.join("box64"), 0xB7);
    let box64 = box64_dir.join("box64");

    let x64_dir = paths.runners_dir().join("wine-x64");
    write_elf(&x64_dir.join("bin/wine"), 0x3E);
    write_elf(&x64_dir.join("bin/wineserver"), 0x3E);

    let arm_dir = paths.runners_dir().join("wine-arm64");
    write_elf(&arm_dir.join("bin/wine"), 0xB7);
    write_elf(&arm_dir.join("bin/wineserver"), 0xB7);

    let x64 = runners::resolve(&paths, "wine-x64").unwrap();
    assert_eq!(x64.arch, Some(BinaryArch::X86_64));
    let prefix = x64.command_prefix();
    assert_eq!(prefix.len(), 2, "prefix: {prefix:?}");
    assert_eq!(prefix[0], box64.to_string_lossy());
    assert!(prefix[1].ends_with("wine-x64/bin/wine"));
    let wineserver = x64.wineserver_command().expect("wineserver command");
    assert_eq!(wineserver.len(), 2, "wineserver: {wineserver:?}");
    assert_eq!(wineserver[0], box64.to_string_lossy());
    assert!(wineserver[1].ends_with("wine-x64/bin/wineserver"));

    let arm = runners::resolve(&paths, "wine-arm64").unwrap();
    assert_eq!(arm.arch, Some(BinaryArch::Aarch64));
    assert!(arm.wrapper.is_none());
    assert!(arm.wineserver_wrapper.is_none());
    let prefix = arm.command_prefix();
    assert_eq!(prefix.len(), 1, "prefix: {prefix:?}");
    assert!(prefix[0].ends_with("wine-arm64/bin/wine"));
    let wineserver = arm.wineserver_command().expect("wineserver command");
    assert_eq!(wineserver.len(), 1, "wineserver: {wineserver:?}");
    assert!(wineserver[0].ends_with("wine-arm64/bin/wineserver"));
}

#[test]
fn glibc_elf_runner_uses_termux_loader() {
    let tmp = test_tempdir();
    let paths = DeckPaths::new(tmp.path().join("deck"));
    paths.ensure_layout().unwrap();

    let dir = paths.runners_dir().join("wine-glibc");
    let wine = dir.join("bin/wine");
    write_elf_with_interp(&wine, 0xB7, "/lib/ld-linux-aarch64.so.1");
    write_elf(&dir.join("bin/wineserver"), 0xB7);

    assert_eq!(
        elf_interpreter(&wine).as_deref(),
        Some("/lib/ld-linux-aarch64.so.1")
    );

    let runtime = runners::resolve(&paths, "wine-glibc").unwrap();
    assert_eq!(runtime.arch, Some(BinaryArch::Aarch64));

    let loader = prefix_dir().join("glibc/lib/ld-linux-aarch64.so.1");
    if !loader.is_file() {
        return;
    }

    let prefix = runtime.command_prefix();
    assert_eq!(prefix[0], loader.to_string_lossy());
    assert!(prefix[0].ends_with("ld-linux-aarch64.so.1"));
    assert!(prefix.iter().any(|arg| arg == "--library-path"));
    assert_eq!(prefix.last().map(String::as_str), Some(wine.to_string_lossy().as_ref()));
}

#[test]
fn proton_container_plan_runs_proton_wine() {
    let tmp = test_tempdir();
    let paths = DeckPaths::new(tmp.path().join("deck"));
    paths.ensure_layout().unwrap();
    let container = create_container(&paths, "probe", WineArch::Win64).unwrap();

    let runner_dir = paths.runners_dir().join("proton-11");
    let wine = runner_dir.join("files/bin/wine");
    write_elf(&wine, 0xB7);
    write_elf(&runner_dir.join("files/bin/wineserver"), 0xB7);

    let session = x11_session(tmp.path());
    let options = ContainerLaunchOptions {
        runner: Some("proton-11".into()),
        ..ContainerLaunchOptions::default()
    };
    let plan = plan_container_launch_with(
        &paths,
        "probe",
        Some(ContainerTool::FileManager),
        &session,
        &options,
    )
    .unwrap();

    let wine_string = wine.to_string_lossy().to_string();
    let references_wine = plan.program == wine || plan.args.iter().any(|arg| arg == &wine_string);
    assert!(
        references_wine,
        "plan program {:?} args {:?} does not reference {}",
        plan.program, plan.args, wine.display()
    );
    assert!(!plan.program.to_string_lossy().contains("box64"));
    assert!(!plan.args.iter().any(|arg| arg.contains("box64")));
    assert!(plan.wineserver_wrapper.is_none());
    assert!(!plan.env.contains_key("BOX64_MMAP32"));
    assert_eq!(
        plan.env.get("WINEPREFIX").map(String::as_str),
        Some(container.path.to_string_lossy().as_ref())
    );
    assert_eq!(plan.env.get("DISPLAY").map(String::as_str), Some(":0"));
    assert_eq!(plan.args.last().map(String::as_str), Some("winefile"));
}

#[test]
fn arm64ec_wine_runner_plan_injects_translator_env() {
    let tmp = test_tempdir();
    let paths = DeckPaths::new(tmp.path().join("deck"));
    paths.ensure_layout().unwrap();
    let container = create_container(&paths, "arm", WineArch::Win64).unwrap();

    let runner_dir = paths.runners_dir().join("wine-arm64");
    write_elf(&runner_dir.join("bin/wine"), 0xB7);
    write_elf(&runner_dir.join("bin/wineserver"), 0xB7);

    let component = translators_dir(&paths).join("fex-core");
    write_file(&component.join("system32/libarm64ecfex.dll"), b"arm64ec");
    write_file(&component.join("system32/libwow64fex.dll"), b"wow64fex");
    write_file(&component.join("aarch64-unix/libarm64ecfex.so"), b"arm64ec-so");
    write_file(&component.join("aarch64-unix/libwow64fex.so"), b"wow64fex-so");

    let env_map = BTreeMap::from([(ENV_TRANSLATOR.to_string(), "fexcore".to_string())]);
    set_container_env(&paths, "arm", &env_map).unwrap();

    let session = x11_session(tmp.path());
    let options = ContainerLaunchOptions {
        runner: Some("wine-arm64".into()),
        ..ContainerLaunchOptions::default()
    };
    let plan = plan_container_launch_with(
        &paths,
        "arm",
        Some(ContainerTool::FileManager),
        &session,
        &options,
    )
    .unwrap();

    assert!(container.system32().join("libarm64ecfex.dll").is_file());
    assert!(container.system32().join("libwow64fex.dll").is_file());
    assert!(container
        .path
        .join(".tdeck-translator/libarm64ecfex.so")
        .is_file());

    let translator_dir = container
        .path
        .join(".tdeck-translator")
        .to_string_lossy()
        .to_string();
    let ld_library_path = plan
        .env
        .get("LD_LIBRARY_PATH")
        .expect("plan LD_LIBRARY_PATH");
    assert!(
        ld_library_path.split(':').any(|part| part == translator_dir),
        "LD_LIBRARY_PATH missing {translator_dir}: {ld_library_path}"
    );
}

#[test]
fn translator_token_prefers_component_with_unix_libraries() {
    let tmp = test_tempdir();
    let paths = DeckPaths::new(tmp.path().join("deck"));
    paths.ensure_layout().unwrap();
    let container = create_container(&paths, "dup", WineArch::Win64).unwrap();

    let root = translators_dir(&paths);
    // Sorts first and matches the fexcore token by name, but carries DLLs only.
    let dll_only = root.join("00-fexcore-dllonly");
    write_file(&dll_only.join("system32/marker-only.dll"), b"dll-only");
    // Sorts after the DLL-only component and carries the UNIX-side FEX libs.
    let full = root.join("zz-fexcore-full");
    write_file(&full.join("system32/libarm64ecfex.dll"), b"arm64ec");
    write_file(&full.join("system32/libwow64fex.dll"), b"wow64fex");
    write_file(&full.join("aarch64-unix/libarm64ecfex.so"), b"arm64ec-so");
    write_file(&full.join("aarch64-unix/libwow64fex.so"), b"wow64fex-so");

    let env_map = BTreeMap::from([(ENV_TRANSLATOR.to_string(), "fexcore".to_string())]);
    inject_container_components(&paths, &container, &env_map, &mut |_| {}).unwrap();

    let dest = container.path.join(".tdeck-translator");
    assert!(dest.join("libarm64ecfex.so").is_file());
    assert!(dest.join("libwow64fex.so").is_file());
    assert!(container.system32().join("libarm64ecfex.dll").is_file());
    assert!(container.system32().join("libwow64fex.dll").is_file());
    assert!(!container.system32().join("marker-only.dll").exists());
}

#[test]
fn dist_and_files_proton_runner_environment() {
    let tmp = test_tempdir();

    let dist_root = tmp.path().join("proton-dist");
    write_file(&dist_root.join("dist/bin/wine"), b"#!/bin/sh\n");
    fs::create_dir_all(dist_root.join("dist/lib/wine/x86_64-windows")).unwrap();
    fs::create_dir_all(dist_root.join("dist/lib/wine/aarch64-windows")).unwrap();
    fs::create_dir_all(dist_root.join("dist/lib/wine/x86_64-unix")).unwrap();
    fs::create_dir_all(dist_root.join("dist/lib/aarch64-linux-gnu")).unwrap();

    let dist_env = env::runner_environment(&dist_root.join("dist/bin/wine"));
    let windows = dist_root
        .join("dist/lib/wine/x86_64-windows")
        .to_string_lossy()
        .to_string();
    let arm_windows = dist_root
        .join("dist/lib/wine/aarch64-windows")
        .to_string_lossy()
        .to_string();
    let unix = dist_root
        .join("dist/lib/wine/x86_64-unix")
        .to_string_lossy()
        .to_string();
    let lib = dist_root.join("dist/lib").to_string_lossy().to_string();
    let multiarch = dist_root
        .join("dist/lib/aarch64-linux-gnu")
        .to_string_lossy()
        .to_string();

    let dll_path = dist_env.get("WINEDLLPATH").expect("dist WINEDLLPATH");
    assert!(dll_path.split(':').any(|part| part == windows), "{dll_path}");
    assert!(dll_path.split(':').any(|part| part == arm_windows), "{dll_path}");
    let ld_path = dist_env
        .get("LD_LIBRARY_PATH")
        .expect("dist LD_LIBRARY_PATH");
    assert!(ld_path.split(':').any(|part| part == lib), "{ld_path}");
    assert!(ld_path.split(':').any(|part| part == unix), "{ld_path}");
    assert!(ld_path.split(':').any(|part| part == multiarch), "{ld_path}");
    let box64_path = dist_env
        .get("BOX64_LD_LIBRARY_PATH")
        .expect("dist BOX64_LD_LIBRARY_PATH");
    assert!(box64_path.split(':').any(|part| part == unix), "{box64_path}");

    let files_root = tmp.path().join("proton-files");
    write_file(&files_root.join("files/bin/wine"), b"#!/bin/sh\n");
    fs::create_dir_all(files_root.join("files/lib/wine/aarch64-windows")).unwrap();
    fs::create_dir_all(files_root.join("files/lib/aarch64-linux-gnu")).unwrap();

    let files_env = env::runner_environment(&files_root.join("files/bin/wine"));
    let files_windows = files_root
        .join("files/lib/wine/aarch64-windows")
        .to_string_lossy()
        .to_string();
    let files_lib = files_root.join("files/lib").to_string_lossy().to_string();
    assert!(files_env
        .get("WINEDLLPATH")
        .expect("files WINEDLLPATH")
        .split(':')
        .any(|part| part == files_windows));
    assert!(files_env
        .get("LD_LIBRARY_PATH")
        .expect("files LD_LIBRARY_PATH")
        .split(':')
        .any(|part| part == files_lib));
}
