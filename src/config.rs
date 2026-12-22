//! Shared settings: what the agent may do, where, and how often. The MCP server re-reads the file
//! on every tool call, so changes made in the TUI apply to a running agent session immediately.
//! A file that cannot be read, does not parse or holds a mistyped value fails closed (read-only,
//! no repository, no folder) instead of silently becoming the permissive default, and the TUI
//! refuses to overwrite such a file with its in-memory copy.

use std::fmt;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde_json::{json, Map, Value};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    ReadOnly,
    Standard,
    Full,
    Custom,
}

impl Mode {
    pub const ALL: [Mode; 4] = [Mode::ReadOnly, Mode::Standard, Mode::Full, Mode::Custom];

    pub fn id(self) -> &'static str {
        match self {
            Mode::ReadOnly => "read-only",
            Mode::Standard => "standard",
            Mode::Full => "full",
            Mode::Custom => "custom",
        }
    }

    pub fn from_id(id: &str) -> Mode {
        match id {
            "read-only" => Mode::ReadOnly,
            "full" => Mode::Full,
            "custom" => Mode::Custom,
            // A missing key asks for "standard" explicitly; anything unrecognized is a typo or
            // damage and must not grant more than the safest mode.
            "standard" => Mode::Standard,
            _ => Mode::ReadOnly,
        }
    }
}

impl fmt::Display for Mode {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.id())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tier {
    Read,
    Write,
    Admin,
}

impl Tier {
    pub fn label(self) -> &'static str {
        match self {
            Tier::Read => "read",
            Tier::Write => "write",
            Tier::Admin => "admin",
        }
    }
}

/// A family of tools - what a user thinks of as one integration. The TUI groups permissions by
/// it, and each provider has a module under `providers/` that owns its tools' schemas and
/// execution.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Provider {
    GitHub,
    Git,
    Images,
    Models3D,
}

impl Provider {
    pub const ALL: [Provider; 4] = [Provider::GitHub, Provider::Git, Provider::Images, Provider::Models3D];

    pub fn label(self) -> &'static str {
        match self {
            Provider::GitHub => "GitHub",
            Provider::Git => "Git",
            Provider::Images => "Images",
            Provider::Models3D => "3D models",
        }
    }

    /// What the provider is for - shown next to it where it has no tools yet.
    pub fn summary(self) -> &'static str {
        match self {
            Provider::GitHub => "repositories, pull requests, issues, releases, Actions",
            Provider::Git => "local repository work with the system git",
            Provider::Images => "drawing and editing images, pixel art, palettes",
            Provider::Models3D => "meshes, voxels, UVs, textures, renders",
        }
    }

    /// The categories of this provider that have at least one tool, in catalog order.
    pub fn categories(self) -> impl Iterator<Item = Category> {
        Category::ALL.into_iter().filter(move |category| category.provider() == self && TOOLS.iter().any(|tool| tool.category == *category))
    }

    /// The MCP entry this provider's tools are served through.
    pub fn part(self) -> Part {
        match self {
            Provider::GitHub | Provider::Git => Part::GitHub,
            Provider::Images => Part::Draw,
            Provider::Models3D => Part::Models,
        }
    }
}

/// One MCP server entry the agent can connect to - a slice of the catalog that can be enabled
/// or disabled on its own. Each part is registered separately in the client, so turning off
/// image generation leaves GitHub working.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Part {
    GitHub,
    Draw,
    Models,
}

impl Part {
    pub const ALL: [Part; 3] = [Part::GitHub, Part::Draw, Part::Models];

    /// The name the client registers it under - the `mcp.servers.<id>` key, and the URL path.
    pub fn id(self) -> &'static str {
        match self {
            Part::GitHub => "github",
            Part::Draw => "draw_image",
            Part::Models => "3dmodel",
        }
    }

    pub fn summary(self) -> &'static str {
        match self {
            Part::GitHub => "GitHub and git tools",
            Part::Draw => "image generation and editing",
            Part::Models => "3D model generation",
        }
    }

    pub fn from_id(id: &str) -> Option<Part> {
        Part::ALL.into_iter().find(|part| part.id() == id)
    }

    /// Whether this part serves a tool - the catalog decides, not the name.
    pub fn allows(self, name: &str) -> bool {
        tool_spec(name).is_some_and(|tool| {
            tool.provider().part() == self
                || tool.everywhere
                || (tool.shared && matches!(self, Part::Draw | Part::Models))
        })
    }

    /// The tools of this part, in catalog order.
    pub fn tools(self) -> impl Iterator<Item = &'static ToolSpec> {
        TOOLS.iter().filter(move |tool| self.allows(tool.name))
    }
}

/// What a tool is for - the groups the TUI's permissions list and the docs are laid out in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Category {
    Account,
    Reading,
    PullRequests,
    Issues,
    Releases,
    Repository,
    Actions,
    Git,
    Canvas,
    PixelArt,
    Editing,
    Analysis,
    Files,
    Meshes,
    UvTexture,
    Voxels,
    Rendering,
    ModelFiles,
    Help,
}

impl Category {
    pub const ALL: [Category; 19] = [
        Category::Account,
        Category::Reading,
        Category::PullRequests,
        Category::Issues,
        Category::Releases,
        Category::Repository,
        Category::Actions,
        Category::Git,
        Category::Canvas,
        Category::PixelArt,
        Category::Editing,
        Category::Analysis,
        Category::Files,
        Category::Meshes,
        Category::UvTexture,
        Category::Voxels,
        Category::Rendering,
        Category::ModelFiles,
        Category::Help,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Category::Account => "Account",
            Category::Reading => "Reading",
            Category::PullRequests => "Pull requests",
            Category::Issues => "Issues",
            Category::Releases => "Releases",
            Category::Repository => "Repository admin",
            Category::Actions => "CI/CD (Actions)",
            Category::Git => "Git",
            Category::Canvas => "Canvas & pixels",
            Category::PixelArt => "Pixel art",
            Category::Editing => "Image editing",
            Category::Analysis => "Analysis",
            Category::Files => "Files",
            Category::Meshes => "Meshes",
            Category::UvTexture => "UV & textures",
            Category::Voxels => "Voxels",
            Category::Rendering => "Rendering",
            Category::ModelFiles => "Model files",
            Category::Help => "Help",
        }
    }

    /// Which provider owns this category - the single place the grouping is decided.
    pub fn provider(self) -> Provider {
        match self {
            Category::Git => Provider::Git,
            Category::Canvas | Category::PixelArt | Category::Editing | Category::Analysis | Category::Files => Provider::Images,
            Category::Meshes | Category::UvTexture | Category::Voxels | Category::Rendering | Category::ModelFiles => Provider::Models3D,
            _ => Provider::GitHub,
        }
    }
}

/// One tool, and what a host needs to know to present it responsibly: how much it can change
/// (`tier`, `destructive`) and whether it only reads (`read_only`), can be repeated safely
/// (`idempotent`) or reaches outside this machine (`open_world`).
pub struct ToolSpec {
    pub category: Category,
    pub name: &'static str,
    pub tier: Tier,
    pub summary: &'static str,
    pub read_only: bool,
    pub destructive: bool,
    pub idempotent: bool,
    pub open_world: bool,
    /// Served by both media parts: file tools are useful wherever media is made, so disabling
    /// one part does not take them away from the other.
    pub shared: bool,
    /// Served by every part, for meta tools (the tool guide) that are not about one provider.
    pub everywhere: bool,
}

impl ToolSpec {
    pub fn provider(&self) -> Provider {
        self.category.provider()
    }
}

const fn tool(category: Category, name: &'static str, tier: Tier, summary: &'static str, destructive: bool, idempotent: bool) -> ToolSpec {
    ToolSpec { category, name, tier, summary, read_only: false, destructive, idempotent, open_world: true, shared: false, everywhere: false }
}

const fn read(category: Category, name: &'static str, summary: &'static str) -> ToolSpec {
    ToolSpec { category, name, tier: Tier::Read, summary, read_only: true, destructive: false, idempotent: true, open_world: true, shared: false, everywhere: false }
}

/// A media tool: it only touches files on this machine, so it is not "open world". It is not
/// marked idempotent - most of them transform or draw over an existing file, where a second
/// call is not a no-op.
const fn local_tool(category: Category, name: &'static str, tier: Tier, summary: &'static str, destructive: bool) -> ToolSpec {
    ToolSpec { category, name, tier, summary, read_only: false, destructive, idempotent: false, open_world: false, shared: false, everywhere: false }
}

const fn local_read(category: Category, name: &'static str, summary: &'static str) -> ToolSpec {
    ToolSpec { category, name, tier: Tier::Read, summary, read_only: true, destructive: false, idempotent: true, open_world: false, shared: false, everywhere: false }
}

/// A file tool both media parts serve - see [`ToolSpec::shared`].
const fn shared_local_tool(category: Category, name: &'static str, tier: Tier, summary: &'static str, destructive: bool) -> ToolSpec {
    ToolSpec { shared: true, ..local_tool(category, name, tier, summary, destructive) }
}

const fn shared_local_read(category: Category, name: &'static str, summary: &'static str) -> ToolSpec {
    ToolSpec { shared: true, ..local_read(category, name, summary) }
}

/// A read-only meta tool every part serves - see [`ToolSpec::everywhere`].
const fn everywhere_read(category: Category, name: &'static str, summary: &'static str) -> ToolSpec {
    ToolSpec { everywhere: true, ..local_read(category, name, summary) }
}

/// Every tool this server offers, and the least a mode must allow for it to run.
///
/// The name is the tool's identity for the agent (`github_*`, `git_*`, `draw_*`, `mesh_*`); the
/// catalog, not the prefix, decides which provider serves it.
pub const TOOLS: &[ToolSpec] = &[
    read(Category::Account, "github_whoami", "which account the token belongs to"),
    read(Category::Reading, "github_list_pull_requests", "list a repository's pull requests"),
    read(Category::Reading, "github_get_pull_request", "one pull request with its branches and state"),
    read(Category::Reading, "github_list_issues", "list a repository's issues"),
    read(Category::Reading, "github_list_branches", "list a repository's branches"),
    read(Category::Reading, "github_list_workflow_runs", "list recent GitHub Actions runs"),
    read(Category::Reading, "github_get_file", "read one file from a repository"),
    read(Category::Reading, "github_search_code", "search code inside one repository"),
    tool(Category::Git, "git_push", Tier::Write, "push a branch with the system git", false, false),
    tool(Category::PullRequests, "github_create_pull_request", Tier::Write, "open a pull request", false, false),
    tool(Category::PullRequests, "github_comment", Tier::Write, "comment on an issue or pull request", false, false),
    tool(Category::Issues, "github_create_issue", Tier::Write, "open an issue", false, false),
    tool(Category::PullRequests, "github_reply_to_review_comment", Tier::Write, "answer a pull request review comment", false, false),
    tool(Category::PullRequests, "github_merge_pull_request", Tier::Admin, "merge a pull request", true, false),
    tool(Category::PullRequests, "github_close_pull_request", Tier::Admin, "close a pull request", true, false),
    tool(Category::Releases, "github_create_release", Tier::Admin, "publish a release", true, false),
    tool(Category::Releases, "github_upload_release_asset", Tier::Admin, "attach a file to a release", false, false),
    tool(Category::Repository, "github_set_branch_protection", Tier::Admin, "protect a branch: reviews, checks, force-push rules", true, true),
    tool(Category::Repository, "github_remove_branch_protection", Tier::Admin, "remove a branch's protection", true, true),
    tool(Category::Repository, "github_delete_branch", Tier::Admin, "delete a branch", true, true),
    read(Category::Repository, "github_get_repository", "one repository's settings and stats"),
    tool(Category::Repository, "github_create_repository", Tier::Write, "create a repository", false, false),
    tool(Category::Repository, "github_update_repository", Tier::Admin, "change a repository's settings, visibility or archive state", true, true),
    tool(Category::Repository, "github_set_repository_topics", Tier::Write, "replace a repository's topics", false, true),
    tool(Category::Repository, "github_delete_repository", Tier::Admin, "delete a repository", true, true),
    read(Category::Actions, "github_list_workflows", "list a repository's GitHub Actions workflows"),
    read(Category::Actions, "github_get_workflow_run", "one workflow run with its jobs"),
    read(Category::Actions, "github_get_job_logs", "the tail of a job's log"),
    read(Category::Actions, "github_list_artifacts", "list a repository's workflow artifacts"),
    tool(Category::Actions, "github_trigger_workflow", Tier::Write, "start a workflow on a branch", false, false),
    tool(Category::Actions, "github_rerun_workflow", Tier::Write, "rerun a workflow run (optionally only its failed jobs)", false, false),
    tool(Category::Actions, "github_cancel_workflow_run", Tier::Write, "cancel a running workflow", false, true),
    // -- the media providers: images (draw_*) and 3D models (mesh_*) --
    local_tool(Category::Canvas, "draw_create", Tier::Write, "create a blank canvas (PNG and friends)", false),
    local_tool(Category::Canvas, "draw_pixels", Tier::Write, "set single pixels or paint rectangles", false),
    local_tool(Category::Canvas, "draw_shapes", Tier::Write, "draw lines, rectangles, ellipses, polygons and triangles", false),
    local_tool(Category::Canvas, "draw_fill", Tier::Write, "flood-fill or globally replace a color", false),
    local_tool(Category::Canvas, "draw_gradient", Tier::Write, "paint a linear or radial gradient", false),
    local_tool(Category::Canvas, "draw_text", Tier::Write, "draw text with the built-in pixel font", false),
    local_tool(Category::PixelArt, "draw_pixel_art", Tier::Write, "turn rows of palette characters into a sprite", false),
    local_tool(Category::PixelArt, "draw_outline", Tier::Write, "add a pixel-art outline around opaque pixels", false),
    local_tool(Category::PixelArt, "draw_dither", Tier::Write, "dither an image down to a palette", false),
    local_read(Category::Analysis, "draw_palette_extract", "extract the dominant palette from an image"),
    local_tool(Category::PixelArt, "draw_palette_apply", Tier::Write, "map an image onto a palette", false),
    local_tool(Category::Editing, "draw_color_replace", Tier::Write, "replace colors, optionally within a tolerance", false),
    local_tool(Category::PixelArt, "draw_sprite_sheet", Tier::Write, "pack frames into a sheet or slice a sheet into frames", false),
    local_tool(Category::PixelArt, "draw_animation", Tier::Write, "assemble frames into an animated GIF", false),
    local_tool(Category::Editing, "draw_resize", Tier::Write, "resize an image (nearest, bilinear, lanczos...)", false),
    local_tool(Category::Editing, "draw_crop", Tier::Write, "crop an image to a rectangle", false),
    local_tool(Category::Editing, "draw_rotate", Tier::Write, "rotate an image by any angle", false),
    local_tool(Category::Editing, "draw_flip", Tier::Write, "flip an image horizontally or vertically", false),
    local_tool(Category::Editing, "draw_composite", Tier::Write, "paste one image over another with blending", false),
    local_tool(Category::Editing, "draw_effect", Tier::Write, "blur, sharpen, edges, posterize and color adjustments", false),
    local_tool(Category::Editing, "draw_convert", Tier::Write, "convert between PNG, JPEG, GIF, BMP, ICO, TIFF and WebP", false),
    local_tool(Category::Editing, "draw_icon", Tier::Write, "build a multi-size .ico from an image", false),
    local_read(Category::Analysis, "draw_analyze", "dimensions, colors, palette and transparency of an image"),
    local_read(Category::Analysis, "draw_preview", "return an image inline so you can look at it"),
    local_tool(Category::Editing, "draw_stamp", Tier::Write, "paste a sprite onto an image with scale, rotation and flipping", false),
    local_tool(Category::Editing, "draw_inpaint", Tier::Write, "repair a masked area by diffusion or from a source image", false),
    local_tool(Category::Analysis, "draw_select_color", Tier::Write, "select pixels by color and report count, bounds and dominant colors", false),
    local_tool(Category::Analysis, "draw_diff", Tier::Write, "compare two images: changed pixels and per-channel differences", false),
    shared_local_read(Category::Files, "draw_list_files", "list images and 3D models in the workspace"),
    shared_local_tool(Category::Files, "draw_delete", Tier::Admin, "delete a file in the workspace", true),
    shared_local_read(Category::Files, "workspace_info", "where relative paths resolve and which folders may be written"),
    shared_local_tool(Category::Files, "access_request", Tier::Write, "ask the user to allow one folder for a while", false),
    // A batch is one request: its own tier is only the floor (read tools stay usable in
    // read-only mode), and every inner call is checked against the mode again.
    ToolSpec {
        category: Category::Files,
        name: "batch",
        tier: Tier::Read,
        summary: "run several media tool calls in one request",
        read_only: false,
        destructive: false,
        idempotent: false,
        open_world: false,
        shared: true,
        everywhere: false,
    },
    local_tool(Category::Meshes, "mesh_primitive", Tier::Write, "create a cube, sphere, cylinder, cone, torus, capsule or plane", false),
    local_tool(Category::Meshes, "mesh_cube", Tier::Write, "a Blockbench-style cube with box or per-face UVs", false),
    local_tool(Category::UvTexture, "mesh_uv_assign", Tier::Write, "map faces onto a texture rectangle", false),
    local_tool(Category::Meshes, "mesh_symmetry", Tier::Write, "mirror a model and merge both halves", false),
    local_tool(Category::ModelFiles, "mesh_import_model", Tier::Write, "import a Minecraft model, Bedrock geometry or .bbmodel", false),
    local_tool(Category::ModelFiles, "mesh_export_model", Tier::Write, "export Minecraft Java/Bedrock models or .bbmodel", false),
    local_tool(Category::Meshes, "mesh_extrude", Tier::Write, "extrude a 2D polygon into a solid", false),
    local_tool(Category::Meshes, "mesh_lathe", Tier::Write, "revolve a profile into a solid", false),
    local_tool(Category::Meshes, "mesh_array", Tier::Write, "duplicate a mesh in a line or a circle", false),
    local_tool(Category::Meshes, "mesh_from_image", Tier::Write, "build a 3D relief, heightmap or voxel model from an image", false),
    local_tool(Category::Meshes, "mesh_transform", Tier::Write, "translate, rotate, scale, center or mirror a mesh", false),
    local_tool(Category::Meshes, "mesh_merge", Tier::Write, "combine several meshes into one", false),
    local_tool(Category::Meshes, "mesh_material", Tier::Write, "set, replace or gradient the colors of a mesh", false),
    local_tool(Category::UvTexture, "mesh_uv_unwrap", Tier::Write, "project UVs and pack the islands into an atlas", false),
    local_tool(Category::UvTexture, "mesh_uv_transform", Tier::Write, "move, scale, rotate or flip UVs", false),
    local_tool(Category::UvTexture, "mesh_uv_pack", Tier::Write, "repack UV islands into the unit square without reprojecting", false),
    local_tool(Category::UvTexture, "mesh_uv_layout", Tier::Write, "draw the UV layout so you can see the unwrap", false),
    local_tool(Category::UvTexture, "mesh_texture", Tier::Write, "apply, generate or bake textures", false),
    local_tool(Category::Meshes, "mesh_weld", Tier::Write, "merge coincident vertices", false),
    local_tool(Category::Meshes, "mesh_triangulate", Tier::Write, "split every face into triangles", false),
    local_tool(Category::Meshes, "mesh_smooth", Tier::Write, "smooth a mesh with Laplacian relaxation", false),
    local_tool(Category::Meshes, "mesh_subdivide", Tier::Write, "subdivide a mesh (Loop subdivision)", false),
    local_read(Category::Rendering, "mesh_info", "bounds, counts, materials and watertightness of a mesh"),
    local_tool(Category::Voxels, "mesh_voxelize", Tier::Write, "turn a mesh into a solid voxel model", false),
    local_tool(Category::Voxels, "mesh_from_voxels", Tier::Write, "turn a voxel model back into a mesh", false),
    local_tool(Category::Meshes, "mesh_boolean", Tier::Write, "union, difference or intersection of two meshes", false),
    local_tool(Category::Meshes, "mesh_split", Tier::Write, "split a mesh into parts by material or loose pieces", false),
    local_tool(Category::Meshes, "mesh_repair", Tier::Write, "weld, fill holes, drop bad faces and orient a mesh outward", false),
    local_tool(Category::Meshes, "mesh_remove", Tier::Write, "remove faces by material, bounds, UV region or direction", true),
    local_tool(Category::Meshes, "mesh_decimate", Tier::Write, "reduce the triangle count", false),
    local_read(Category::Rendering, "mesh_render", "render a mesh to an inline preview image"),
    local_tool(Category::Rendering, "mesh_turntable", Tier::Write, "render a rotating GIF preview", false),
    local_tool(Category::ModelFiles, "mesh_export", Tier::Write, "convert a mesh to OBJ, STL, PLY, glTF, GLB or MagicaVoxel", false),
    local_tool(Category::Voxels, "mesh_revoxel", Tier::Write, "rebuild a voxel model as a clean mesh with UVs (cubes, quads or triangles)", false),
    local_tool(Category::Meshes, "mesh_align", Tier::Write, "align a mesh to target points with a least-squares rigid transform", false),
    local_read(Category::UvTexture, "mesh_uv_pick", "the face and 3D point under a UV coordinate"),
    local_read(Category::UvTexture, "mesh_uv_project", "the UV of a 3D point on a face"),
    local_tool(Category::ModelFiles, "mc_export_bundle", Tier::Write, "write a Minecraft resource-pack bundle (json, obj, mtl, png)", false),
    local_read(Category::ModelFiles, "mc_model_lint", "check an OBJ model against its Minecraft json and textures"),
    local_read(Category::Rendering, "mc_display_pose", "render a model in the display poses from its json"),
    shared_local_tool(Category::Files, "file_history", Tier::Write, "list or restore earlier versions of a saved file", false),
    everywhere_read(Category::Help, "tools_guide", "a full summary of every tool, its part, arguments and tier"),
];

pub fn tool_spec(name: &str) -> Option<&'static ToolSpec> {
    TOOLS.iter().find(|tool| tool.name == name)
}

#[derive(Clone, Debug)]
pub struct Config {
    pub mode: Mode,
    /// The tools the agent may call; authoritative only in custom mode.
    pub enabled: Vec<String>,
    /// Repositories (`owner/repo`) the agent may touch; empty means all of them. When the
    /// file on disk could not be trusted ([`Config::problem`]) no repository is allowed.
    pub allowed_repos: Vec<String>,
    pub rate_limit_per_minute: u32,
    /// Ask the user (through the MCP client) before admin tools run.
    pub confirm_admin: bool,
    /// Let the agent ask for a tool its mode disabled - the user decides per call.
    pub allow_requests: bool,
    /// The localhost port the TUI serves the MCP endpoint on (one path per part).
    pub port: u16,
    /// Folders tools may touch, absolute or relative to the workspace. Empty means no folder
    /// restriction at all: any absolute path works except Easy MCP's own state folders. A
    /// non-empty list is the boundary - a path outside every entry is refused.
    pub allowed_roots: Vec<String>,
    /// Base folder for relative paths. Unset means the home folder (the process directory
    /// only when no home folder is known).
    pub workspace: Option<String>,
    /// Why the file this config came from could not be trusted, if it could not: it was
    /// unreadable, was not JSON, or had a mistyped/invalid setting. Such a config is
    /// read-only, allows no repository and no folder, and is never written back over the file.
    pub problem: Option<String>,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            mode: Mode::Standard,
            enabled: Vec::new(),
            allowed_repos: Vec::new(),
            rate_limit_per_minute: 30,
            confirm_admin: true,
            allow_requests: true,
            port: DEFAULT_PORT,
            allowed_roots: Vec::new(),
            workspace: None,
            problem: None,
        }
    }
}

/// Where the TUI's MCP endpoint listens unless config.json says otherwise.
pub const DEFAULT_PORT: u16 = 7317;

/// The placeholder in a failed config: not a shape GitHub could ever name, so every real
/// repository is denied while the list is still non-empty (which some callers read as "all").
const IMPOSSIBLE_REPO: &str = "invalid-config/!";

impl Config {
    pub fn allows(&self, name: &str, tier: Tier) -> bool {
        match self.mode {
            Mode::ReadOnly => tier == Tier::Read,
            Mode::Standard => tier != Tier::Admin,
            Mode::Full => true,
            Mode::Custom => self.enabled.iter().any(|tool| tool == name),
        }
    }

    /// Every tool a mode enables, in catalog order - what the TUI toggles start from.
    pub fn preset(mode: Mode) -> Vec<String> {
        TOOLS
            .iter()
            .filter(|tool| match mode {
                Mode::ReadOnly => tool.tier == Tier::Read,
                Mode::Standard => tool.tier != Tier::Admin,
                Mode::Full => true,
                Mode::Custom => false,
            })
            .map(|tool| tool.name.to_string())
            .collect()
    }

    /// The tools allowed right now, for the TUI to toggle as one set.
    pub fn effective(&self) -> Vec<String> {
        TOOLS.iter().filter(|tool| self.allows(tool.name, tool.tier)).map(|tool| tool.name.to_string()).collect()
    }

    pub fn repo_allowed(&self, repo: &str) -> bool {
        if self.problem.is_some() {
            return false;
        }
        self.allowed_repos.is_empty() || self.allowed_repos.iter().any(|allowed| allowed.eq_ignore_ascii_case(repo))
    }

    /// Why the loaded config could not be trusted, if it could not.
    pub fn problem(&self) -> Option<&str> {
        self.problem.as_deref()
    }

    /// A config that could not be trusted: read-only, no folder (`paths` checks `problem`) and
    /// an impossible repository entry - an empty `allowed_repos` would mean "every repository"
    /// to callers that only test for emptiness.
    fn failed(problem: impl Into<String>) -> Config {
        Config { mode: Mode::ReadOnly, allowed_repos: vec![IMPOSSIBLE_REPO.into()], problem: Some(problem.into()), ..Config::default() }
    }

    /// A config from a JSON document, failing closed: an invalid document gives a read-only
    /// config that allows no repository or folder, with the reason in [`Config::problem`].
    pub fn from_json(value: &Value) -> Config {
        match Config::try_from_json(value) {
            Ok(config) => config,
            Err(problem) => Config::failed(problem),
        }
    }

    /// The strict half of [`Config::from_json`]: every known key must have the right type and a
    /// usable value. A missing key means its default; a present but invalid one is an error,
    /// never a silently empty list - an empty `allowedRoots` or `allowedRepos` means "no
    /// restriction", so a typo or a wrong type must not turn into one.
    pub fn try_from_json(value: &Value) -> Result<Config, String> {
        let object = match value {
            Value::Object(object) => object,
            _ => return Err("the config must be a JSON object".into()),
        };
        const KNOWN: [&str; 9] = [
            "mode",
            "enabled",
            "allowedRepos",
            "rateLimitPerMinute",
            "confirmAdmin",
            "allowRequests",
            "port",
            "allowedRoots",
            "workspace",
        ];
        if let Some(key) = object.keys().find(|key| !KNOWN.contains(&key.as_str())) {
            return Err(format!("unknown setting '{key}' - a typo would silently widen access"));
        }
        let mode = match object.get("mode") {
            None => Mode::Standard,
            Some(Value::String(id)) => {
                let mode = Mode::from_id(id);
                // `from_id` maps anything unrecognized to the safest mode; the file itself
                // must still be reported as damaged rather than silently downgraded.
                if mode == Mode::ReadOnly && id != "read-only" {
                    return Err(format!("unknown mode '{id}'"));
                }
                mode
            }
            Some(_) => return Err("mode must be a string".into()),
        };
        let boolean = |key: &str, default: bool| -> Result<bool, String> {
            match object.get(key) {
                None => Ok(default),
                Some(Value::Bool(value)) => Ok(*value),
                Some(_) => Err(format!("{key} must be true or false")),
            }
        };
        let enabled = string_list(object, "enabled")?;
        let allowed_repos = string_list(object, "allowedRepos")?;
        for repo in &allowed_repos {
            if !valid_repo(repo) {
                return Err(format!("allowedRepos entry '{repo}' does not look like owner/repo"));
            }
        }
        let allowed_roots = string_list(object, "allowedRoots")?;
        let rate_limit_per_minute = match object.get("rateLimitPerMinute") {
            None => 30,
            Some(value) => value.as_u64().map(|limit| limit.clamp(1, 600) as u32).ok_or("rateLimitPerMinute must be a whole number")?,
        };
        let port = match object.get("port") {
            None => DEFAULT_PORT,
            Some(value) => match value.as_u64() {
                Some(port) if (1..=65535).contains(&port) => port as u16,
                _ => return Err("port must be a whole number from 1 to 65535".into()),
            },
        };
        let workspace = match object.get("workspace") {
            // `null` is how `to_json` writes "unset", so it round-trips as unset.
            None | Some(Value::Null) => None,
            // The text is trimmed here; `~` expands where it is used (paths::workspace_root).
            Some(Value::String(text)) => {
                let text = text.trim();
                if text.contains('\0') {
                    return Err("workspace contains a NUL character".into());
                }
                if text.is_empty() {
                    None
                } else {
                    Some(text.to_string())
                }
            }
            Some(_) => return Err("workspace must be a string".into()),
        };
        Ok(Config {
            mode,
            enabled,
            allowed_repos,
            rate_limit_per_minute,
            confirm_admin: boolean("confirmAdmin", true)?,
            allow_requests: boolean("allowRequests", true)?,
            port,
            allowed_roots,
            workspace,
            problem: None,
        })
    }

    pub fn to_json(&self) -> Value {
        json!({
            "mode": self.mode.id(),
            "enabled": self.enabled,
            "allowedRepos": self.allowed_repos,
            "rateLimitPerMinute": self.rate_limit_per_minute,
            "confirmAdmin": self.confirm_admin,
            "allowRequests": self.allow_requests,
            "port": self.port,
            "allowedRoots": self.allowed_roots,
            "workspace": self.workspace,
        })
    }
}

/// One string-list setting: absent means empty, present must be an array of non-empty strings.
/// A partial conversion (drop the bad items) would turn `[42]` into an empty list, which for
/// `allowedRoots`/`allowedRepos` means "no restriction" - the opposite of what the user wrote.
fn string_list(object: &Map<String, Value>, key: &str) -> Result<Vec<String>, String> {
    let Some(value) = object.get(key) else { return Ok(Vec::new()) };
    let Value::Array(items) = value else { return Err(format!("{key} must be an array of strings")) };
    let mut out = Vec::with_capacity(items.len());
    for (index, item) in items.iter().enumerate() {
        let Value::String(text) = item else { return Err(format!("{key}[{index}] must be a string")) };
        let text = text.trim();
        if text.is_empty() {
            return Err(format!("{key}[{index}] is empty"));
        }
        if text.contains('\0') {
            return Err(format!("{key}[{index}] contains a NUL character"));
        }
        out.push(text.to_string());
    }
    Ok(out)
}

/// The same `owner/repo` shape the TUI accepts.
fn valid_repo(repo: &str) -> bool {
    matches!(repo.split_once('/'), Some((owner, name)) if !owner.is_empty() && !name.is_empty() && !name.contains('/'))
        && !repo.chars().any(char::is_whitespace)
}

/// The folder `%APPDATA%` (or `$XDG_CONFIG_HOME`, or `~/.config`) points at, before the app name.
fn config_base() -> PathBuf {
    #[cfg(test)]
    if let Some(base) = test_config_base() {
        return base;
    }
    std::env::var_os("APPDATA")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from))
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")))
        .unwrap_or_else(|| PathBuf::from("."))
}

/// `%APPDATA%\easy-mcp` on Windows, `~/.config/easy-mcp` elsewhere.
///
/// Earlier builds lived in `github-mcp`; its files are copied over once so the rename does not
/// look like a fresh install.
pub fn config_dir() -> PathBuf {
    let base = config_base();
    migrate_legacy(&base);
    base.join("easy-mcp")
}

/// Every folder that holds Easy MCP's own state: the current config folder and the pre-rename
/// `github-mcp` folder it may have been migrated from. The agent may touch neither - a tool
/// that could rewrite `config.json`, `access-grants.json` or the old folder's files would
/// widen its own permissions.
pub fn state_dirs() -> Vec<PathBuf> {
    let base = config_base();
    vec![base.join("easy-mcp"), base.join("github-mcp")]
}

static MIGRATED: std::sync::Once = std::sync::Once::new();

/// Copies the settings and the audit history of the pre-rename folder, once per process and
/// once across processes (a marker file in the new folder), so an already existing (maybe
/// empty) new folder does not block it. The sign-in itself lives in the OS keychain and needs
/// no migration.
fn migrate_legacy(base: &Path) {
    MIGRATED.call_once(|| {
        let _ = migrate_legacy_once(base);
    });
}

/// The testable half of [`migrate_legacy`]: copies each file atomically (a crash can never
/// leave half a config behind) and writes the marker only after every copy succeeded.
fn migrate_legacy_once(base: &Path) -> Result<bool, String> {
    let old = base.join("github-mcp");
    let new = base.join("easy-mcp");
    if !old.is_dir() {
        return Ok(false);
    }
    let marker = new.join(".migrated-from-github-mcp");
    if marker.exists() {
        return Ok(false);
    }
    std::fs::create_dir_all(&new).map_err(|error| format!("could not create {}: {error}", new.display()))?;
    for file in ["config.json", "audit.jsonl"] {
        let from = old.join(file);
        let to = new.join(file);
        if from.is_file() && !to.exists() {
            copy_atomically(&from, &to)?;
        }
    }
    std::fs::write(&marker, "migrated from github-mcp\n").map_err(|error| format!("could not write {}: {error}", marker.display()))?;
    Ok(true)
}

/// Copies `from` to `to` through a flushed temporary file and a rename, so a reader never
/// sees a partial copy.
fn copy_atomically(from: &Path, to: &Path) -> Result<(), String> {
    let temporary = to.with_extension(format!("{}.tmp", std::process::id()));
    let result = (|| -> std::io::Result<()> {
        std::fs::copy(from, &temporary)?;
        // Write access: Windows only flushes a handle that may write.
        std::fs::OpenOptions::new().read(true).write(true).open(&temporary)?.sync_all()?;
        std::fs::rename(&temporary, to)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&temporary);
    }
    result.map_err(|error| format!("could not migrate {} to {}: {error}", from.display(), to.display()))
}

pub fn config_path() -> PathBuf {
    config_dir().join("config.json")
}

/// The config as it is on disk. A missing file means the defaults (read and write, no admin);
/// a file that exists but cannot be read, does not parse or holds an invalid setting fails
/// closed: read-only mode, no repository and no folder, with the reason in
/// [`Config::problem`] - a half-written, unreadable or broken file must never widen what the
/// agent may do.
pub fn load() -> Config {
    load_from(&config_path())
}

/// The testable half of [`load`]: only a missing file falls back to the defaults.
fn load_from(path: &Path) -> Config {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Config::default(),
        Err(error) => return Config::failed(format!("could not read {}: {error}", path.display())),
    };
    match serde_json::from_str::<Value>(text.trim_start_matches('\u{feff}')) {
        Ok(value) => Config::from_json(&value),
        Err(error) => Config::failed(format!("{} is not valid JSON: {error}", path.display())),
    }
}

/// Written whole or not at all: a reader (the server loads it on every call) must never see a
/// truncated file, so the text goes to a temporary file that then replaces the old one.
pub fn save(config: &Config) -> Result<(), String> {
    save_to(&config_path(), config)
}

/// Serializes this process's config writers (the file lock below covers other processes).
static SAVE_LOCK: Mutex<()> = Mutex::new(());

/// The testable half of [`save`].
///
/// It refuses to write a config that was not loaded successfully, and - under a cross-process
/// file lock - refuses to replace an existing file that does not parse or holds an invalid
/// setting: the TUI must never turn a user's typo into the defaults. The temporary name
/// carries the process id and `sync_all` makes the text durable before the rename.
fn save_to(path: &Path, config: &Config) -> Result<(), String> {
    if let Some(problem) = &config.problem {
        return Err(format!("not saving a config that was not loaded successfully: {problem}"));
    }
    let _guard = SAVE_LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|error| format!("could not create {}: {error}", parent.display()))?;
    }
    let _lock = lock_file(path)?;
    // Re-check under the lock: another process may have written a file this instance never
    // loaded, and replacing it with our older copy would lose that edit.
    match std::fs::read_to_string(path) {
        Ok(text) => {
            let value = serde_json::from_str::<Value>(text.trim_start_matches('\u{feff}'))
                .map_err(|error| format!("refusing to replace {}: it is not valid JSON ({error}) - fix it by hand first", path.display()))?;
            Config::try_from_json(&value)
                .map_err(|error| format!("refusing to replace {}: {error} - fix it by hand first", path.display()))?;
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(format!("refusing to replace {}: it could not be read ({error})", path.display())),
    }
    let text = serde_json::to_string_pretty(&config.to_json()).map_err(|error| error.to_string())?;
    let temporary = path.with_extension(format!("json.{}.tmp", std::process::id()));
    let mut file = std::fs::File::create(&temporary).map_err(|error| format!("could not write {}: {error}", temporary.display()))?;
    file.write_all((text + "\n").as_bytes())
        .map_err(|error| format!("could not write {}: {error}", temporary.display()))?;
    file.sync_all().map_err(|error| format!("could not flush {}: {error}", temporary.display()))?;
    drop(file);
    replace_file(&temporary, path).map_err(|error| {
        let _ = std::fs::remove_file(&temporary);
        format!("could not replace {}: {error}", path.display())
    })
}

/// Opens (and creates) the sibling lock file of `path` and takes an exclusive advisory lock,
/// held until the returned file is dropped. Two processes writing the same file take turns
/// instead of racing between read and rename.
fn lock_file(path: &Path) -> Result<std::fs::File, String> {
    let lock = path.with_extension("lock");
    if let Some(parent) = lock.parent() {
        std::fs::create_dir_all(parent).map_err(|error| format!("could not create {}: {error}", parent.display()))?;
    }
    let file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(&lock)
        .map_err(|error| format!("could not open {}: {error}", lock.display()))?;
    file.lock().map_err(|error| format!("could not lock {}: {error}", lock.display()))?;
    Ok(file)
}

/// Replaces `path` with `temporary` in one step, keeping the original's permissions: a plain
/// rename would give the new file the folder's default mode and drop a tightened one (0600).
/// On Windows the system's `ReplaceFileW` merges the original ACL; a plain rename remains the
/// fallback when that is not possible.
pub(crate) fn replace_file(temporary: &Path, path: &Path) -> std::io::Result<()> {
    if let Ok(metadata) = std::fs::metadata(path) {
        std::fs::set_permissions(temporary, metadata.permissions())?;
    }
    #[cfg(windows)]
    {
        if path.exists() {
            match replace_file_windows(temporary, path) {
                Ok(()) => return Ok(()),
                Err(error) => {
                    // ReplaceFileW may have consumed the replacement; a rename would then
                    // only hide the real error.
                    if !temporary.exists() {
                        return Err(error);
                    }
                }
            }
        }
    }
    std::fs::rename(temporary, path)
}

#[cfg(windows)]
fn replace_file_windows(temporary: &Path, path: &Path) -> std::io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    #[link(name = "kernel32")]
    extern "system" {
        fn ReplaceFileW(
            replaced: *const u16,
            replacement: *const u16,
            backup: *const u16,
            flags: u32,
            exclude: *mut std::ffi::c_void,
            reserved: *mut std::ffi::c_void,
        ) -> i32;
    }
    let wide = |path: &Path| -> Vec<u16> { path.as_os_str().encode_wide().chain(std::iter::once(0)).collect() };
    let (replaced, replacement) = (wide(path), wide(temporary));
    let result = unsafe { ReplaceFileW(replaced.as_ptr(), replacement.as_ptr(), std::ptr::null(), 0, std::ptr::null_mut(), std::ptr::null_mut()) };
    if result != 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}

#[cfg(test)]
thread_local! {
    /// Tests point the state folder at a scratch directory; it is per thread so two tests in
    /// one binary never see each other's override.
    static TEST_CONFIG_BASE: std::cell::RefCell<Option<PathBuf>> = const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
fn test_config_base() -> Option<PathBuf> {
    TEST_CONFIG_BASE.with(|value| value.borrow().clone())
}

/// Clears the override when dropped, even if the test panics.
#[cfg(test)]
pub struct TestConfigBase;

#[cfg(test)]
impl Drop for TestConfigBase {
    fn drop(&mut self) {
        TEST_CONFIG_BASE.with(|value| *value.borrow_mut() = None);
    }
}

/// Tests must not read or write the user's real config folder; point it at a scratch base.
#[cfg(test)]
pub fn use_test_config_base(base: PathBuf) -> TestConfigBase {
    TEST_CONFIG_BASE.with(|value| *value.borrow_mut() = Some(base));
    TestConfigBase
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_category_has_a_tool_and_every_tool_a_known_category() {
        for tool in TOOLS {
            assert!(Category::ALL.contains(&tool.category), "{} has a category outside the catalog", tool.name);
        }
        for category in Category::ALL {
            assert!(TOOLS.iter().any(|tool| tool.category == category), "{category:?} is empty");
        }
    }

    #[test]
    fn media_categories_stay_inside_their_part() {
        for tool in TOOLS {
            let part = tool.provider().part();
            assert!(part.allows(tool.name), "{} is not served by {part:?}", tool.name);
        }
    }

    #[test]
    fn the_uv_layout_writes_an_image() {
        let layout = tool_spec("mesh_uv_layout").expect("mesh_uv_layout is in the catalog");
        assert_eq!(layout.tier, Tier::Write, "mesh_uv_layout can write the PNG named by its output argument");
        assert!(!layout.read_only);
    }

    #[test]
    fn a_broken_mode_falls_back_to_read_only() {
        assert_eq!(Config::from_json(&json!({})).mode, Mode::Standard, "an absent mode is the default");
        assert_eq!(Config::from_json(&json!({ "mode": "full" })).mode, Mode::Full);
        assert_eq!(Config::from_json(&json!({ "mode": "nonsense" })).mode, Mode::ReadOnly);
        assert_eq!(Config::from_json(&json!({ "mode": 3 })).mode, Mode::ReadOnly, "a mode must be a string");
        assert_eq!(Config::from_json(&json!(["mode", "full"])).mode, Mode::ReadOnly, "the root must be an object");
        assert_eq!(Config::from_json(&json!("full")).mode, Mode::ReadOnly);
        assert_eq!(Config::from_json(&Value::Null).mode, Mode::ReadOnly);
    }

    #[test]
    fn the_workspace_text_is_trimmed() {
        assert_eq!(Config::from_json(&json!({ "workspace": "  D:/work  " })).workspace.as_deref(), Some("D:/work"));
        assert_eq!(Config::from_json(&json!({ "workspace": "   " })).workspace, None, "blank means unset");
    }

    #[test]
    fn the_batch_and_access_tools_are_served_by_both_media_parts() {
        let access = tool_spec("access_request").expect("access_request is in the catalog");
        assert!(Part::Draw.allows(access.name) && Part::Models.allows(access.name));
        let batch = tool_spec("batch").expect("batch is in the catalog");
        assert!(Part::Draw.allows(batch.name) && Part::Models.allows(batch.name));
        // Its tier is the floor, not the ceiling: the inner calls carry their own tiers.
        assert_eq!(batch.tier, Tier::Read);
        assert!(!batch.read_only);
    }

    #[test]
    fn an_unreadable_config_fails_closed() {
        let dir = std::env::temp_dir().join(format!("easy-mcp-config-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("test folder");
        // A missing file means the defaults...
        assert_eq!(load_from(&dir.join("missing.json")).mode, Mode::Standard);
        // ...and anything that exists but cannot be read or parsed means reads only.
        assert_eq!(load_from(&dir).mode, Mode::ReadOnly, "a folder is not a readable config");
        let broken = dir.join("broken.json");
        std::fs::write(&broken, "{ not json").expect("write");
        assert_eq!(load_from(&broken).mode, Mode::ReadOnly);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn save_replaces_the_file_and_leaves_no_temporary() {
        let dir = std::env::temp_dir().join(format!("easy-mcp-save-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("test folder");
        let path = dir.join("config.json");
        let config = Config { mode: Mode::Full, allowed_repos: vec!["owner/repo".into()], ..Config::default() };
        save_to(&path, &config).expect("save");
        save_to(&path, &Config::default()).expect("save over an existing file");
        let text = std::fs::read_to_string(&path).expect("read back");
        assert_eq!(Config::from_json(&serde_json::from_str(&text).expect("valid json")).mode, Mode::Standard);
        let leftovers: Vec<String> = std::fs::read_dir(&dir)
            .expect("read the folder")
            .filter_map(|entry| entry.ok())
            .map(|entry| entry.file_name().to_string_lossy().to_string())
            .filter(|name| name.ends_with(".tmp"))
            .collect();
        assert!(leftovers.is_empty(), "temporary files left: {leftovers:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_mistyped_setting_fails_closed_instead_of_widening_access() {
        for document in [
            json!({ "allowedRoots": "D:/work" }),
            json!({ "allowedRoots": [42] }),
            json!({ "allowedRoots": null }),
            json!({ "allowedRoots": ["  "] }),
            json!({ "allowedRoot": ["D:/work"] }),
            json!({ "allowedRepos": [42] }),
            json!({ "allowedRepos": ["not-a-repo"] }),
            json!({ "mode": "nonsense" }),
            json!({ "port": "7317" }),
            json!({ "confirmAdmin": "yes" }),
            json!({ "workspace": 7 }),
        ] {
            let config = Config::from_json(&document);
            assert_eq!(config.mode, Mode::ReadOnly, "{document}");
            assert!(config.problem().is_some(), "{document} must carry a reason");
            // Non-empty on purpose: callers that only test `is_empty()` must not read it as "all".
            assert!(!config.allowed_repos.is_empty(), "{document}");
            assert!(!config.repo_allowed("owner/repo"), "{document} must not allow a repository");
        }
        // The valid empty list still means "no restriction", and a missing key means the default.
        let empty = Config::from_json(&json!({ "allowedRoots": [], "allowedRepos": [] }));
        assert!(empty.problem().is_none(), "{:?}", empty.problem());
        assert!(empty.repo_allowed("owner/repo"));
    }

    #[test]
    fn a_config_round_trips_through_its_own_json() {
        let config = Config {
            mode: Mode::Custom,
            enabled: vec!["draw_create".into()],
            allowed_repos: vec!["owner/repo".into()],
            rate_limit_per_minute: 5,
            confirm_admin: false,
            allow_requests: false,
            port: 1234,
            allowed_roots: vec!["D:/work".into()],
            workspace: None,
            problem: None,
        };
        let parsed = Config::try_from_json(&config.to_json()).expect("the writer's own output is valid");
        assert_eq!(parsed.mode, config.mode);
        assert_eq!(parsed.allowed_roots, config.allowed_roots);
        assert_eq!(parsed.allowed_repos, config.allowed_repos);
        assert_eq!(parsed.workspace, None, "null round-trips as unset");
    }

    #[test]
    fn save_refuses_to_replace_a_file_it_could_not_load() {
        let dir = std::env::temp_dir().join(format!("easy-mcp-save-broken-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("test folder");
        let path = dir.join("config.json");
        let broken = "{ \"mode\": \"full\"";
        std::fs::write(&path, broken).expect("write");
        let error = save_to(&path, &Config::default()).expect_err("must refuse broken JSON");
        assert!(error.contains("refusing"), "{error}");
        assert_eq!(std::fs::read_to_string(&path).expect("read back"), broken, "the file is untouched");
        // Parseable but invalid is refused too: it is still a file this process never loaded.
        let invalid = r#"{"allowedRoots":"D:/work"}"#;
        std::fs::write(&path, invalid).expect("write");
        save_to(&path, &Config::default()).expect_err("must refuse an invalid setting");
        assert_eq!(std::fs::read_to_string(&path).expect("read back"), invalid);
        // A config that did not load successfully is never written, even to a fresh path.
        let failed = Config::from_json(&json!({ "allowedRoots": 3 }));
        save_to(&dir.join("fresh.json"), &failed).expect_err("must refuse a failed config");
        assert!(!dir.join("fresh.json").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_legacy_folder_is_migrated_once() {
        let base = std::env::temp_dir().join(format!("easy-mcp-migrate-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let old = base.join("github-mcp");
        std::fs::create_dir_all(&old).expect("legacy folder");
        std::fs::write(old.join("config.json"), "legacy").expect("write");
        let _state = use_test_config_base(base.clone());
        assert_eq!(state_dirs(), vec![base.join("easy-mcp"), base.join("github-mcp")]);
        assert!(migrate_legacy_once(&base).expect("migrate"));
        assert_eq!(std::fs::read_to_string(base.join("easy-mcp").join("config.json")).expect("migrated"), "legacy");
        assert!(base.join("easy-mcp").join(".migrated-from-github-mcp").exists());
        // A later edit in the new folder is not overwritten by a second migration.
        std::fs::write(base.join("easy-mcp").join("config.json"), "newer").expect("write");
        assert!(!migrate_legacy_once(&base).expect("second run"));
        assert_eq!(std::fs::read_to_string(base.join("easy-mcp").join("config.json")).expect("kept"), "newer");
        let _ = std::fs::remove_dir_all(&base);
    }

    #[cfg(unix)]
    #[test]
    fn a_saved_config_keeps_its_permissions() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("easy-mcp-save-mode-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("test folder");
        let path = dir.join("config.json");
        std::fs::write(&path, "{}").expect("write");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).expect("chmod");
        save_to(&path, &Config::default()).expect("save");
        let mode = std::fs::metadata(&path).expect("metadata").permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "the renamed file kept the original mode");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
