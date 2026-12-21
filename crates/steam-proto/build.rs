//! Compiles the vendored Steam `.proto` files into Rust with prost.
//! Uses `protox` (pure-Rust protobuf compiler) so no system `protoc` is needed.

const PROTOS: &[&str] = &[
    "steammessages_base.proto",
    "encrypted_app_ticket.proto",
    "enums.proto",
    "steammessages_unified_base.steamclient.proto",
    "steammessages_clientserver.proto",
    "steammessages_clientserver_2.proto",
    "steammessages_clientserver_login.proto",
    "steammessages_clientserver_appinfo.proto",
    "steammessages_clientserver_userstats.proto",
    "steammessages_clientserver_lbs.proto",
    "steammessages_clientserver_friends.proto",
    "steammessages_friendmessages.steamclient.proto",
    "steammessages_auth.steamclient.proto",
    "steammessages_contentsystem.steamclient.proto",
    "content_manifest.proto",
    "steammessages_cloud.steamclient.proto",
];

fn main() {
    let files: Vec<String> = PROTOS.iter().map(|p| format!("proto/{p}")).collect();
    for f in &files {
        println!("cargo:rerun-if-changed={f}");
    }
    let fds = protox::compile(&files, ["proto"]).expect("compiling Steam protos");
    prost_build::Config::new()
        .compile_fds(fds)
        .expect("generating Rust from Steam protos");
}
