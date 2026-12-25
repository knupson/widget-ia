fn main() {
    // rust-embed include-exclude requiere globset, que no está en el caché offline.
    // Preparar una raíz segura también evita incluir credenciales en el binario.
    let out = std::path::PathBuf::from(std::env::var_os("OUT_DIR").unwrap());
    let public = out.join("public");
    if public.exists() {
        std::fs::remove_dir_all(&public).unwrap();
    }
    copy_public(std::path::Path::new("../src/public"), &public);
    std::fs::write(
        out.join("assets.rs"),
        format!(
            "#[derive(RustEmbed)]\n#[folder = {:?}]\nstruct Assets;\n",
            public.to_string_lossy()
        ),
    )
    .unwrap();
    println!("cargo:rerun-if-changed=../src/public");
    tauri_build::build();
}

fn copy_public(source: &std::path::Path, dest: &std::path::Path) {
    std::fs::create_dir_all(dest).unwrap();
    for entry in std::fs::read_dir(source).unwrap() {
        let entry = entry.unwrap();
        let name = entry.file_name();
        let lower = name.to_string_lossy().to_lowercase();
        if lower.starts_with('.')
            || lower.ends_with(".apk")
            || (lower.starts_with("config") && lower.ends_with(".json"))
        {
            continue;
        }
        let kind = entry.file_type().unwrap();
        if kind.is_dir() {
            copy_public(&entry.path(), &dest.join(name));
        } else if kind.is_file() {
            std::fs::copy(entry.path(), dest.join(name)).unwrap();
        }
    }
}
