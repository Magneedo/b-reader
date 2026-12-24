//! Packs styles, scripts and the licences, so that the program is smaller and
//! browsers load less.

use std::{env, fs};

fn main() {
    println!("cargo:rerun-if-changed=src/web");
    let out = env::var("OUT_DIR").expect("cargo sets it");
    for file in fs::read_dir("src/web").expect("src/web") {
        let path = file.expect("a file").path();
        let name = path.file_name().expect("a name").to_string_lossy().into_owned();
        if !name.ends_with(".css") && !name.ends_with(".js") && name != "licenses.txt" {
            continue;
        }
        let data = fs::read(&path).expect("a file");
        let mut crc = !0u32;
        for byte in &data {
            crc ^= *byte as u32;
            for _ in 0..8 {
                crc = (crc >> 1) ^ ((crc & 1) * 0xedb8_8320);
            }
        }
        let mut gz = vec![31, 139, 8, 0, 0, 0, 0, 0, 2, 255];
        gz.extend(miniz_oxide::deflate::compress_to_vec(&data, 10));
        gz.extend((!crc).to_le_bytes());
        gz.extend((data.len() as u32).to_le_bytes());
        fs::write(format!("{out}/{name}.gz"), gz).expect("OUT_DIR");
    }
}
