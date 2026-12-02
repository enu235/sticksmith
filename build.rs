fn main() {
    // Manifest (Common Controls v6, PerMonitorV2 DPI) and icon for the GUI binary only.
    embed_resource::compile_for("sticksmith-gui.rc", ["sticksmith-gui"], embed_resource::NONE)
        .manifest_required()
        .unwrap();
}
