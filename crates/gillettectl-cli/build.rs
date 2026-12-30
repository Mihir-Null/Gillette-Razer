fn main() {
    #[cfg(windows)]
    {
        use std::env;
        use std::path::PathBuf;
        use std::process::Command;

        let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
        let ico = manifest_dir.join("../../assets/icons/app.ico");
        println!("cargo:rerun-if-changed={}", ico.display());

        let out_dir = PathBuf::from(env::var("OUT_DIR").unwrap());
        let rc_file = out_dir.join("app.rc");
        let res_file = out_dir.join("app.res");
        let ico_escaped = ico.canonicalize().unwrap_or(ico).display().to_string().replace('\\', "\\\\").replace("\\\\?\\\\", "");
        std::fs::write(&rc_file, format!("1 ICON \"{}\"\n", ico_escaped)).unwrap();

        let status = Command::new("rc.exe")
            .args(["/nologo", "/fo"])
            .arg(&res_file)
            .arg(&rc_file)
            .status();

        if let Ok(s) = status {
            if s.success() {
                println!("cargo:rustc-link-arg-bins={}", res_file.display());
            }
        }
    }
}
