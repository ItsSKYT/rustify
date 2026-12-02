fn main() {
    println!("cargo:rerun-if-changed=assets/rustify.ico");
    println!("cargo:rerun-if-changed=proto");

    // Spotify's protobuf schemas (vendored from librespot, MIT – see proto/LICENSE-librespot).
    protobuf_codegen::Codegen::new()
        .pure()
        .includes(["proto"])
        .inputs([
            "proto/metadata.proto",
            "proto/extended_metadata.proto",
            "proto/entity_extension_data.proto",
            "proto/extension_kind.proto",
            "proto/playlist4_external.proto",
            "proto/playlist_permission.proto",
            "proto/lens-model.proto",
            "proto/signal-model.proto",
            "proto/restrictions.proto",
        ])
        .cargo_out_dir("proto")
        .run_from_script();

    #[cfg(windows)]
    {
        // Resource ID 1: GPUI loads the window/taskbar icon from it.
        let mut res = winresource::WindowsResource::new();
        res.set_icon_with_id("assets/rustify.ico", "1");
        res.set("FileDescription", "Rustify");
        res.set("ProductName", "Rustify");
        if let Err(e) = res.compile() {
            println!("cargo:warning=icon resource not embedded: {e}");
        }
    }
}
