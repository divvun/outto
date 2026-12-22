fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=Cargo.toml");
    println!("cargo:rerun-if-env-changed=OUTTO_BUILD_VERSION");
    if std::env::var("CARGO_CFG_TARGET_ENV").unwrap_or_default() == "msvc" {
        // LOAD_LIBRARY_SEARCH_SYSTEM32 for the DLLs loaded before main, where
        // outto_windows::startup sees to the rest: none from the folder an
        // elevated installer was started in.
        println!("cargo:rustc-link-arg-bins=/DEPENDENTLOADFLAG:0x800");
        // The flag says nothing of what those DLLs load in turn: rstrtmgr took
        // bcrypt from that folder. The ones Windows does not keep loaded for
        // every program wait until they are used, after main has begun.
        for dll in ["dwmapi", "rstrtmgr", "uxtheme"] {
            println!("cargo:rustc-link-arg-bins=/DELAYLOAD:{dll}.dll");
        }
        println!("cargo:rustc-link-arg-bins=delayimp.lib");
    }
    if std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default() == "windows" {
        let mut res = tauri_winres::WindowsResource::new();
        // CI's full build version (outto-core's build script checks it); the
        // FileVersion stays the crate's numeric version.
        if let Some(version) = std::env::var("OUTTO_BUILD_VERSION")
            .ok()
            .filter(|v| !v.is_empty())
        {
            res.set("ProductVersion", &version);
        }
        res.set_manifest(
            r#"<assembly xmlns="urn:schemas-microsoft-com:asm.v1" manifestVersion="1.0">
  <trustInfo xmlns="urn:schemas-microsoft-com:asm.v3">
    <security>
      <requestedPrivileges>
        <requestedExecutionLevel level="requireAdministrator" uiAccess="false"/>
      </requestedPrivileges>
    </security>
  </trustInfo>
</assembly>"#,
        );
        res.compile().unwrap();
    }
}
