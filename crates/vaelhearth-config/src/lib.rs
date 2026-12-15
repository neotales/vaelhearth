//! Multi-format configuration discovery, parsing, normalization, and export.

#![forbid(unsafe_code)]

pub mod discovery;
pub mod export;
pub mod merge;
pub mod parsers;

pub use discovery::{
    ConfigFormat, DiscoveredProject, ENTRY_FILENAMES, discover_local_overlay,
    discover_project_entry, resolve_explicit_entry,
};
pub use export::{ExportFormat, export_project};
pub use merge::merge_projects;
pub use parsers::{
    VAELGET_ONLY_PACKAGE_FIELDS, VAELHEARTH_ONLY_TOOL_FIELDS, is_vaelget_tool_object_with,
    is_vaelget_tool_shorthand, parse_packages_value, parse_project_str, parse_static_file,
    parse_tools_value, parse_vaelenv_dotenv, strip_jsonc,
};
