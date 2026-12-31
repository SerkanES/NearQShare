fn main() {
    println!("cargo:rerun-if-changed=src/proto_src");
    // protoc comes from a crate, so nothing has to be installed to build.
    let protoc = protoc_bin_vendored::protoc_bin_path().expect("no bundled protoc for this PC");
    prost_build::Config::new()
        .protoc_executable(protoc)
        .compile_protos(
            &[
                "src/proto_src/device_to_device_messages.proto",
                "src/proto_src/offline_wire_formats.proto",
                "src/proto_src/securegcm.proto",
                "src/proto_src/securemessage.proto",
                "src/proto_src/ukey.proto",
                "src/proto_src/wire_format.proto",
            ],
            &["src/proto_src"],
        )
        .unwrap();
}
