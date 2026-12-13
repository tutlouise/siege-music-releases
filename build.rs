//! Embeds the Windows manifest. The point: `SegmentHeap`, Windows' newer allocator
//! (what Edge uses), which hands freed memory back to the system. With the old heap,
//! parsing one big YouTube answer left ~5 MB reserved for the rest of the run.
//!
//! Record the public source revision for the --version command.
use embed_manifest::manifest::HeapType;
use embed_manifest::{embed_manifest, new_manifest};

fn main() {
    if std::env::var_os("CARGO_CFG_WINDOWS").is_some() {
        embed_manifest(new_manifest("SiegeMusic").heap_type(HeapType::SegmentHeap)).expect("embed the manifest");
    }
    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        embed_icon();
    }
    let git = |args: &[&str]| {
        std::process::Command::new("git")
            .args(args)
            .output()
            .ok()
            .filter(|o| o.status.success())
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
            .filter(|s| !s.is_empty())
    };
    let commit = git(&["rev-parse", "HEAD"]).unwrap_or_else(|| "unknown".into());
    println!("cargo:rustc-env=SIEGE_MUSIC_COMMIT={commit}");
    // rebuild when HEAD moves (a commit, a checkout): HEAD itself, the branch it names
    for p in ["HEAD", "packed-refs"] {
        if let Some(path) = git(&["rev-parse", "--git-path", p]) {
            println!("cargo:rerun-if-changed={path}");
        }
    }
    if let Some(r) = git(&["symbolic-ref", "-q", "HEAD"])
        && let Some(path) = git(&["rev-parse", "--git-path", &r])
    {
        println!("cargo:rerun-if-changed={path}");
    }
    println!("cargo:rerun-if-changed=build.rs");
}

/// Puts assets/logo.ico into both exes as icon resource 1, the one Explorer shows for
/// the exe, its desktop and Start-menu shortcuts and a pinned taskbar button (the
/// running window's own icon is set in main.rs). The video window loads it by that id.
/// Written as a .res file, which MSVC's linker takes as it is: no rc.exe needed.
fn embed_icon() {
    let ico = std::fs::read("assets/logo.ico").expect("read assets/logo.ico");
    let u16_at = |i: usize| u16::from_le_bytes([ico[i], ico[i + 1]]);
    let u32_at = |i: usize| u32::from_le_bytes([ico[i], ico[i + 1], ico[i + 2], ico[i + 3]]);
    let count = u16_at(4);

    // one resource in .res form: header (type and name as ids), then the data, each
    // padded to 4 bytes
    fn entry(res: &mut Vec<u8>, kind: u16, id: u16, flags: u16, data: &[u8]) {
        res.extend((data.len() as u32).to_le_bytes());
        res.extend(32u32.to_le_bytes()); // header size
        for v in [0xFFFF, kind, 0xFFFF, id] {
            res.extend(u16::to_le_bytes(v));
        }
        res.extend(0u32.to_le_bytes()); // data version
        res.extend(flags.to_le_bytes());
        res.extend(0x0409u16.to_le_bytes()); // US English
        res.extend([0u8; 8]); // version, characteristics
        res.extend(data);
        res.resize(res.len().next_multiple_of(4), 0);
    }
    const RT_ICON: u16 = 3;
    const RT_GROUP_ICON: u16 = 14;
    let mut res = Vec::new();
    entry(&mut res, 0, 0, 0, &[]); // a .res file starts with an empty entry
    // the icon group: the .ico's directory, with each offset replaced by an image id
    let mut group = ico[..6].to_vec();
    for n in 0..count {
        let e = 6 + 16 * n as usize;
        let (size, offset) = (u32_at(e + 8) as usize, u32_at(e + 12) as usize);
        entry(&mut res, RT_ICON, n + 1, 0x1010, &ico[offset..offset + size]);
        group.extend(&ico[e..e + 12]);
        group.extend((n + 1).to_le_bytes());
    }
    entry(&mut res, RT_GROUP_ICON, 1, 0x1030, &group);

    let out = std::path::PathBuf::from(std::env::var_os("OUT_DIR").expect("OUT_DIR")).join("icon.res");
    std::fs::write(&out, res).expect("write icon.res");
    println!("cargo:rustc-link-arg-bins={}", out.display());
    println!("cargo:rerun-if-changed=assets/logo.ico");
}
