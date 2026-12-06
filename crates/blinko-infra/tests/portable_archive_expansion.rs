//! Probe actual forged-stream memory in a fresh process, without unsafe allocation
//! hooks or any production test instrumentation.
#[cfg(target_os = "linux")]
#[test]
fn underdeclared_deflate_expansion_stops_before_materializing_the_stream() {
    use blinko_infra::operations::archive::inventory;
    use std::{io::Write, process::Command};
    fn high_water_kib() -> u64 {
        std::fs::read_to_string("/proc/self/status")
            .unwrap()
            .lines()
            .find_map(|line| {
                line.strip_prefix("VmHWM:")
                    .map(|rest| rest.split_whitespace().next().unwrap().parse().unwrap())
            })
            .unwrap()
    }
    if let Ok(path) = std::env::var("BLINKO_EXPANSION_FIXTURE") {
        let bytes = std::fs::read(path).unwrap();
        let baseline = high_water_kib();
        assert!(inventory(&bytes, 100 * 1024 * 1024).is_err());
        let growth = high_water_kib().saturating_sub(baseline);
        assert!(
            growth < 8 * 1024,
            "underdeclared 32 MiB deflate stream consumed {growth} KiB of resident memory before rejection; reads must stop at declared 32 bytes plus sentinel"
        );
        return;
    }
    let mut zip = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    zip.start_file(
        "forged.md",
        zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated),
    )
    .unwrap();
    zip.write_all(&vec![b'x'; 32 * 1024 * 1024]).unwrap();
    let mut bytes = zip.finish().unwrap().into_inner();
    // CRC and compressed stream remain correct for the complete 32 MiB output;
    // both directory and local declared uncompressed sizes lie consistently.
    for index in 0..bytes.len() - 46 {
        if &bytes[index..index + 4] == b"PK\x01\x02" {
            bytes[index + 24..index + 28].copy_from_slice(&32u32.to_le_bytes());
        }
        if &bytes[index..index + 4] == b"PK\x03\x04" {
            bytes[index + 22..index + 26].copy_from_slice(&32u32.to_le_bytes());
        }
    }
    let path = std::env::temp_dir().join(format!("archive-expansion-{}.zip", uuid::Uuid::new_v4()));
    std::fs::write(&path, bytes).unwrap();
    let result = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "underdeclared_deflate_expansion_stops_before_materializing_the_stream",
            "--nocapture",
        ])
        .env("BLINKO_EXPANSION_FIXTURE", &path)
        .output()
        .unwrap();
    std::fs::remove_file(path).unwrap();
    assert!(
        result.status.success(),
        "fresh-process expansion probe failed:\n{}\n{}",
        String::from_utf8_lossy(&result.stdout),
        String::from_utf8_lossy(&result.stderr)
    );
}
