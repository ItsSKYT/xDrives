fn main() {
    println!("cargo:rerun-if-changed=assets");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let mut r = winresource::WindowsResource::new();
        // Kolejność jak w `Protocol::icon`.
        let drives = ["sftp", "webdav", "ftp", "ftps", "smb", "s3", "gdrive", "onedrive", "dropbox"];
        for (i, n) in drives.iter().enumerate() {
            r.set_icon_with_id(&format!("assets/drives/{n}.ico"), &(i + 2).to_string());
        }
        r.set_icon_with_id("assets/icon.ico", "1").set("ProductName", "xDrives").set("FileDescription", "xDrives");
        r.compile().expect("zasoby Windows");
    }
}
