fn main() {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../src/lib/bindings.ts");
    hyprlayer_app_lib::export_bindings(&path).expect("bindings must export cleanly");
}
