//! Embeds the Windows resources: the app icon and the version metadata Explorer shows.
//!
//! Only Windows *targets* carry an icon resource - the check is the target OS, not the host
//! the build script happens to run on.

fn main() {
    println!("cargo:rerun-if-changed=assets/easy-mcp.ico");

    #[cfg(windows)]
    {
        if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
            return;
        }
        let mut resource = tauri_winres::WindowsResource::new();
        resource
            .set_icon("assets/easy-mcp.ico")
            .set("ProductName", "Easy MCP")
            .set("FileDescription", "An MCP server for GitHub, git and media tools, with a permission TUI")
            .set("LegalCopyright", "Easy MCP contributors - GPL-3.0-only");
        if let Err(error) = resource.compile() {
            panic!("could not embed the Windows icon resource: {error}");
        }
    }
}
