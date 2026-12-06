//! Lists the Proton builds rusty-vapor finds on this machine, the default first,
//! and the Steam Linux Runtimes named on the command line.
//! `cargo run -p steam-core --example compat_tools [SteamLinuxRuntime_sniper …]`

use steam_core::compat;

fn main() {
    let tools = compat::detect();
    if tools.is_empty() {
        println!("No Proton found (only looked on Linux).");
    }
    for tool in &tools {
        let status = match tool.missing_runtime() {
            Some(appid) => format!("needs runtime app {appid}, not installed"),
            None => "ready".to_owned(),
        };
        println!("{:<28} {status}", tool.name);
        println!("    {}", tool.dir.display());
        if let Ok(command) = tool.command("waitforexitandrun") {
            println!("    {command:?}");
        }
    }
    println!("official client: {:?}", compat::official_client_root());
    for name in std::env::args().skip(1) {
        match compat::find_runtime(&name) {
            Some(runtime) => println!("{name}: {:?}", runtime.command("waitforexitandrun")),
            None => println!("{name}: not installed"),
        }
    }
}
