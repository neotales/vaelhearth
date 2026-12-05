//! `vael:tools` host module: declarative `requireTool` and imperative in-task
//! `installTool`, `ensureTool`, `whichTool`, `toolPath`, `listTools`.

use std::rc::Rc;

use rquickjs::function::Opt;
use rquickjs::{Array, Ctx, Function, Object, Result, Value};
use vaelhearth_core::{FORMAT_VERSION, Project, SourceSpan, ToolDeclaration, ToolScope};
use vaelhearth_policy::Capability;

use crate::host::{HostContext, HostModule, ToolInstallRequest, ToolStatusInfo, throw_js_error};

pub struct ToolsModule;

impl HostModule for ToolsModule {
    fn specifier(&self) -> &'static str {
        "vael:tools"
    }

    fn exports(&self) -> &[&str] {
        &[
            "requireTool",
            "listTools",
            "whichTool",
            "toolPath",
            "installTool",
            "ensureTool",
        ]
    }

    #[allow(clippy::too_many_lines)]
    fn build_object<'js>(&self, ctx: &Ctx<'js>, host: &Rc<HostContext>) -> Result<Object<'js>> {
        let obj = Object::new(ctx.clone())?;

        // requireTool(spec) - registers a required tool declaratively on the project
        let host_req = Rc::clone(host);
        obj.set(
            "requireTool",
            Function::new(
                ctx.clone(),
                move |ctx: Ctx<'js>, spec: Value<'js>| -> Result<()> {
                    let req = parse_tool_spec(&ctx, &spec)?;
                    let mut guard = host_req.evaluated_project.borrow_mut();
                    let project = guard.get_or_insert_with(|| Project {
                        format_version: FORMAT_VERSION,
                        ..Project::default()
                    });
                    project.tools.push(ToolDeclaration {
                        id: req.id,
                        version: req.version,
                        provider: req.provider,
                        url: req.url,
                        sha256: req.sha256,
                        binaries: req.binaries,
                        scope: ToolScope::Project,
                        source: SourceSpan::new("vaelenv.ts", 1, 1),
                    });
                    Ok(())
                },
            )?,
        )?;

        let bridge = host.tool_bridge.clone();
        obj.set(
            "listTools",
            Function::new(ctx.clone(), move |ctx: Ctx<'js>| -> Result<Array<'js>> {
                let Some(b) = bridge.as_ref() else {
                    return Err(throw_js_error(
                        &ctx,
                        "VH_TOOLS_UNAVAILABLE",
                        "tool manager bridge is not initialized in this context",
                    ));
                };
                let items = b
                    .list_tools()
                    .map_err(|d| throw_js_error(&ctx, &d.code, &d.message))?;
                let arr = Array::new(ctx.clone())?;
                for (i, item) in items.into_iter().enumerate() {
                    arr.set(i, status_to_js(&ctx, &item)?)?;
                }
                Ok(arr)
            })?,
        )?;

        let bridge = host.tool_bridge.clone();
        obj.set(
            "whichTool",
            Function::new(
                ctx.clone(),
                move |ctx: Ctx<'_>, binary: String| -> Result<Option<String>> {
                    let Some(b) = bridge.as_ref() else {
                        return Err(throw_js_error(
                            &ctx,
                            "VH_TOOLS_UNAVAILABLE",
                            "tool manager bridge is not initialized in this context",
                        ));
                    };
                    b.which_tool(&binary)
                        .map_err(|d| throw_js_error(&ctx, &d.code, &d.message))
                },
            )?,
        )?;

        let bridge = host.tool_bridge.clone();
        obj.set(
            "toolPath",
            Function::new(
                ctx.clone(),
                move |ctx: Ctx<'_>, id: String| -> Result<Option<String>> {
                    let Some(b) = bridge.as_ref() else {
                        return Err(throw_js_error(
                            &ctx,
                            "VH_TOOLS_UNAVAILABLE",
                            "tool manager bridge is not initialized in this context",
                        ));
                    };
                    b.tool_path(&id)
                        .map_err(|d| throw_js_error(&ctx, &d.code, &d.message))
                },
            )?,
        )?;

        let bridge = host.tool_bridge.clone();
        let policy = host.policy.clone();
        obj.set(
            "installTool",
            Function::new(
                ctx.clone(),
                move |ctx: Ctx<'js>,
                      spec: Value<'js>,
                      _opts: Opt<Object<'js>>|
                      -> Result<Object<'js>> {
                    policy
                        .require(Capability::ToolInstall, "vael:tools.installTool")
                        .map_err(|d| throw_js_error(&ctx, &d.code, &d.message))?;
                    let Some(b) = bridge.as_ref() else {
                        return Err(throw_js_error(
                            &ctx,
                            "VH_TOOLS_UNAVAILABLE",
                            "tool manager bridge is not initialized in this context",
                        ));
                    };
                    let req = parse_tool_spec(&ctx, &spec)?;
                    let status = b
                        .install_tool(req)
                        .map_err(|d| throw_js_error(&ctx, &d.code, &d.message))?;
                    status_to_js(&ctx, &status)
                },
            )?,
        )?;

        let bridge = host.tool_bridge.clone();
        let policy = host.policy.clone();
        obj.set(
            "ensureTool",
            Function::new(
                ctx.clone(),
                move |ctx: Ctx<'js>, spec: Value<'js>| -> Result<Object<'js>> {
                    policy
                        .require(Capability::ToolInstall, "vael:tools.ensureTool")
                        .map_err(|d| throw_js_error(&ctx, &d.code, &d.message))?;
                    let Some(b) = bridge.as_ref() else {
                        return Err(throw_js_error(
                            &ctx,
                            "VH_TOOLS_UNAVAILABLE",
                            "tool manager bridge is not initialized in this context",
                        ));
                    };
                    let req = parse_tool_spec(&ctx, &spec)?;
                    let status = b
                        .ensure_tool(req)
                        .map_err(|d| throw_js_error(&ctx, &d.code, &d.message))?;
                    status_to_js(&ctx, &status)
                },
            )?,
        )?;

        Ok(obj)
    }
}

fn parse_tool_spec<'js>(ctx: &Ctx<'js>, spec: &Value<'js>) -> Result<ToolInstallRequest> {
    if let Some(id) = spec.as_string() {
        return Ok(ToolInstallRequest {
            id: id.to_string()?,
            ..ToolInstallRequest::default()
        });
    }
    if let Some(obj) = spec.as_object() {
        let id: String = obj.get("id").map_err(|_| {
            throw_js_error(ctx, "VH_TOOLS_ARGUMENT", "tool spec object requires `id`")
        })?;
        return Ok(ToolInstallRequest {
            id,
            version: obj.get("version").unwrap_or(None),
            provider: obj.get("provider").unwrap_or(None),
            url: obj.get("url").unwrap_or(None),
            sha256: obj.get("sha256").unwrap_or(None),
            binaries: obj.get("binaries").unwrap_or_default(),
            locked: obj.get("locked").unwrap_or(false),
        });
    }
    Err(throw_js_error(
        ctx,
        "VH_TOOLS_ARGUMENT",
        "expected tool id string or specification object",
    ))
}

fn status_to_js<'js>(ctx: &Ctx<'js>, status: &ToolStatusInfo) -> Result<Object<'js>> {
    let out = Object::new(ctx.clone())?;
    out.set("id", status.id.as_str())?;
    out.set("version", status.version.as_deref())?;
    out.set("installed", status.installed)?;
    out.set("binDir", status.bin_dir.as_deref())?;
    out.set("binaries", status.binaries.clone())?;
    Ok(out)
}
