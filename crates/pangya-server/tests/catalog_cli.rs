//! `pangya-server catalog check`: config-free, names the failing file and error variant, and
//! exits non-zero so a deploy can gate a restart on it.

use std::{fs, path::Path, process::Command};

use sha2::{Digest as _, Sha256};

fn table(base: &Path, filename: &str, kind: &str, type_ids: &[u32]) -> String {
    let mut bytes = Vec::new();
    bytes.extend_from_slice(&u16::try_from(type_ids.len()).expect("count").to_le_bytes());
    bytes.extend_from_slice(&0_u16.to_le_bytes());
    bytes.extend_from_slice(&13_u32.to_le_bytes());
    for type_id in type_ids {
        bytes.extend_from_slice(&1_u32.to_le_bytes());
        bytes.extend_from_slice(&type_id.to_le_bytes());
        bytes.extend_from_slice(&[0; 8]);
    }
    fs::write(base.join(filename), &bytes).expect("table");
    let digest: String = Sha256::digest(&bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    format!(
        "[[files]]\nfilename = \"{filename}\"\nsha256 = \"{digest}\"\nkind = \"{kind}\"\n\
         count = {}\nbinding = 0\nversion = 13\nrecord_size = 16\n\n",
        type_ids.len()
    )
}

fn check(dir: &Path) -> (bool, String) {
    let output = Command::new(env!("CARGO_BIN_EXE_pangya-server"))
        .args(["catalog", "check", "--dir"])
        .arg(dir)
        .output()
        .expect("run");
    (
        output.status.success(),
        String::from_utf8_lossy(&output.stdout).into_owned(),
    )
}

#[test]
fn catalog_check_reports_each_file_and_gates_on_failure() {
    let base = std::env::temp_dir().join(format!("pangya-catalog-cli-{}", std::process::id()));
    let _ = fs::remove_dir_all(&base);
    fs::create_dir_all(&base).expect("temp");
    let mut manifest = String::from("manifest_version = 3\n\n");
    manifest += &table(&base, "Character.iff", "character", &[0x0400_0000]);
    manifest += &table(&base, "ClubSet.iff", "club_set", &[0x1000_0000]);
    manifest += &table(&base, "Ball.iff", "ball", &[0x1400_0000]);
    fs::write(base.join("manifest.toml"), &manifest).expect("manifest");
    let (ok, stdout) = check(&base);
    assert!(ok, "{stdout}");
    assert!(stdout.contains("ok Ball.iff Ball 1"), "{stdout}");
    assert!(stdout.contains("catalog ok fingerprint "), "{stdout}");

    // A row tagged outside its family is the failure homelab hit; the check names the file.
    manifest += &table(&base, "Achievement.iff", "achievement", &[0x9900_0001]);
    fs::write(base.join("manifest.toml"), &manifest).expect("manifest");
    let (ok, stdout) = check(&base);
    assert!(!ok, "{stdout}");
    assert!(
        stdout.contains("FAIL Achievement.iff Achievement Structure"),
        "{stdout}"
    );
    assert!(stdout.contains("catalog FAIL Structure"), "{stdout}");
    fs::remove_dir_all(base).expect("cleanup");
}
