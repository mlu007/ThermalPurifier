//! Generate the Windows icon and Explorer version details in Rust.
//! No external resource compiler, shell script or runtime assets are required.
use std::{env, fs, path::PathBuf};

fn word(out: &mut Vec<u8>, v: u16) {
    out.extend(v.to_le_bytes());
}
fn dword(out: &mut Vec<u8>, v: u32) {
    out.extend(v.to_le_bytes());
}
fn align(out: &mut Vec<u8>) {
    while out.len() % 4 != 0 {
        out.push(0);
    }
}
fn utf16(s: &str) -> Vec<u8> {
    s.encode_utf16()
        .chain(Some(0))
        .flat_map(u16::to_le_bytes)
        .collect()
}
fn resource(out: &mut Vec<u8>, ty: u16, id: u16, value: &[u8]) {
    align(out);
    dword(out, value.len() as u32);
    dword(out, 32);
    for v in [65535, ty, 65535, id] {
        word(out, v);
    }
    dword(out, 0);
    word(out, if ty == 0 { 0 } else { 0x1030 });
    word(out, if ty == 0 { 0 } else { 0x409 });
    dword(out, 0);
    dword(out, 0);
    out.extend(value);
    align(out);
}
fn block(key: &str, text: bool, value: &[u8], children: Vec<Vec<u8>>) -> Vec<u8> {
    let mut buf = Vec::new();
    word(&mut buf, 0);
    word(
        &mut buf,
        if text { value.len() / 2 } else { value.len() } as u16,
    );
    word(&mut buf, u16::from(text));
    buf.extend(utf16(key));
    align(&mut buf);
    buf.extend(value);
    for child in children {
        align(&mut buf);
        buf.extend(child);
    }
    let length = u16::try_from(buf.len()).unwrap();
    buf[..2].copy_from_slice(&length.to_le_bytes());
    buf
}
fn version() -> Vec<u8> {
    let v = env!("CARGO_PKG_VERSION");
    let part = |s: &str| s.parse::<u16>().unwrap() as u32;
    let hi = part(env!("CARGO_PKG_VERSION_MAJOR")) << 16 | part(env!("CARGO_PKG_VERSION_MINOR"));
    let lo = part(env!("CARGO_PKG_VERSION_PATCH")) << 16;
    let fixed = [
        0xFEEF04BDu32,
        0x10000,
        hi,
        lo,
        hi,
        lo,
        0x3f,
        0,
        0x40004,
        1,
        0,
        0,
        0,
    ];
    let data: Vec<u8> = fixed.into_iter().flat_map(u32::to_le_bytes).collect();
    let strings = [
        ("FileDescription", "ThermalPurifier"),
        ("ProductName", "ThermalPurifier"),
        ("FileVersion", v),
        ("ProductVersion", v),
        ("OriginalFilename", "ThermalPurifier.exe"),
        ("LegalCopyright", "ThermalPurifier contributors | MIT"),
    ]
    .into_iter()
    .map(|(key, s)| block(key, true, &utf16(s), vec![]))
    .collect();
    let table = block("040904B0", true, &[], strings);
    let translation = block("Translation", false, &[0x09, 0x04, 0xb0, 0x04], vec![]);
    block(
        "VS_VERSION_INFO",
        false,
        &data,
        vec![
            block("StringFileInfo", true, &[], vec![table]),
            block("VarFileInfo", true, &[], vec![translation]),
        ],
    )
}
fn main() {
    println!("cargo:rerun-if-changed=windows/airflow.ico");
    println!("cargo:rerun-if-changed=Cargo.toml");
    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows")
        || env::var("CARGO_CFG_TARGET_ENV").as_deref() != Ok("msvc")
    {
        return;
    }
    let ico = include_bytes!("windows/airflow.ico");
    assert_eq!(&ico[..4], &[0, 0, 1, 0]);
    let mut group = ico[..6].to_vec();
    let mut res = vec![];
    resource(&mut res, 0, 0, &[]);
    for i in 0..u16::from_le_bytes([ico[4], ico[5]]) {
        let start = 6 + 16 * i as usize;
        let entry = &ico[start..start + 16];
        let size = u32::from_le_bytes(entry[8..12].try_into().unwrap()) as usize;
        let offset = u32::from_le_bytes(entry[12..16].try_into().unwrap()) as usize;
        resource(&mut res, 3, i + 1, &ico[offset..offset + size]);
        group.extend(&entry[..12]);
        word(&mut group, i + 1);
    }
    resource(&mut res, 14, 1, &group);
    resource(&mut res, 16, 1, &version());
    let path = PathBuf::from(env::var_os("OUT_DIR").unwrap()).join("thermal.res");
    fs::write(&path, res).unwrap();
    println!("cargo:rustc-link-arg-bin=thermal-tray={}", path.display());
}
