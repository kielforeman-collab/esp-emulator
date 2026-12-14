//! Generates the message types from `proto/esp_cosim.proto` (same
//! protox route as esp-part: no protoc needed).

const PROTO_DIR: &str = "../../proto";

fn main() {
    let dir = std::env::var("ESP_COSIM_PROTO_DIR").unwrap_or_else(|_| PROTO_DIR.into());
    let files =
        protox::compile(["esp_cosim.proto"], [dir.as_str()]).expect("compile esp_cosim.proto");
    prost_build::Config::new()
        .btree_map(["."])
        .compile_fds(files)
        .expect("generate the Rust types");
    println!("cargo:rerun-if-changed={dir}/esp_cosim.proto");
    println!("cargo:rerun-if-env-changed=ESP_COSIM_PROTO_DIR");
}
