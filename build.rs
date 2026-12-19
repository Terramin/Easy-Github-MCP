//! Embeds the Windows resources: the app icon and the version metadata Explorer shows.
//!
//! Only Windows binaries carry an icon resource; on other targets there is nothing to do.

fn main() {
    println!("cargo:rerun-if-changed=assets/github-mcp.ico");

    #[cfg(windows)]
    {
        let mut resource = tauri_winres::WindowsResource::new();
        resource
            .set_icon("assets/github-mcp.ico")
            .set("ProductName", "github-mcp")
            .set("FileDescription", "A stdio MCP server that lets an agent drive GitHub")
            .set("LegalCopyright", "GPL-3.0-only");
        if let Err(error) = resource.compile() {
            panic!("could not embed the Windows icon resource: {error}");
        }
    }
}
