//! Lists the Proton builds rusty-vapor finds on this machine, the default first.
//! `cargo run -p steam-core --example compat_tools`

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
}
