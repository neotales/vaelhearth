//! `vael:hearth` host module: `defineConfig` (alias `defineEnv`), `env`, `context`, `projectRoot`, `registerSecret`.

use std::rc::Rc;

use indexmap::IndexMap;
use rquickjs::{Ctx, Function, Object, Result, Value};
use vaelhearth_core::{
    DotenvImport, EntryFilter, EnvironmentEntry, FORMAT_VERSION, InventoryHost, PathOperation,
    Project, RemoteModuleSpec, SourceSpan, VaultDeclaration, WorkspaceConfig,
};

use crate::host::{HostContext, HostModule, throw_js_error};

pub struct HearthModule;

impl HostModule for HearthModule {
    fn specifier(&self) -> &'static str {
        "vael:hearth"
    }

    fn exports(&self) -> &[&str] {
        &[
            "defineConfig",
            "defineEnv",
            "env",
            "context",
            "projectRoot",
            "registerSecret",
        ]
    }

    fn build_object<'js>(&self, ctx: &Ctx<'js>, host: &Rc<HostContext>) -> Result<Object<'js>> {
        let obj = Object::new(ctx.clone())?;

        // defineConfig(config) + deprecated alias defineEnv(config)
        let host_def = Rc::clone(host);
        let define_fn = Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>, config: Object<'js>| -> Result<Object<'js>> {
                // `vael:hearth` defineConfig/defineEnv is the legacy
                // registering door: record provenance before ingestion
                // so a portable `vael:env` load in the same evaluation
                // can be rejected as mixed at the single ingestion
                // point. The inert `vael:env` helpers never do this.
                host_def.mark_legacy_registration();
                ingest_project_object(&ctx, &host_def, &config)?;
                Ok(config)
            },
        )?;
        obj.set("defineConfig", define_fn.clone())?;
        obj.set("defineEnv", define_fn)?;

        // env helper object
        let env_obj = Object::new(ctx.clone())?;
        let env_get = Rc::clone(&host.env);
        env_obj.set(
            "get",
            Function::new(ctx.clone(), move |key: String| -> Option<String> {
                env_get.borrow().get(&key).cloned()
            })?,
        )?;
        let env_set = Rc::clone(&host.env);
        env_obj.set(
            "set",
            Function::new(ctx.clone(), move |key: String, value: String| {
                env_set.borrow_mut().insert(key, value);
            })?,
        )?;
        let env_has = Rc::clone(&host.env);
        env_obj.set(
            "has",
            Function::new(ctx.clone(), move |key: String| -> bool {
                env_has.borrow().contains_key(&key)
            })?,
        )?;
        let env_all = Rc::clone(&host.env);
        env_obj.set(
            "all",
            Function::new(ctx.clone(), move |ctx: Ctx<'js>| -> Result<Object<'js>> {
                let out = Object::new(ctx)?;
                for (k, v) in env_all.borrow().iter() {
                    out.set(k.as_str(), v.as_str())?;
                }
                Ok(out)
            })?,
        )?;
        obj.set("env", env_obj)?;

        // context()
        let active_ctx = host.active_context.clone();
        obj.set(
            "context",
            Function::new(ctx.clone(), move || active_ctx.clone())?,
        )?;

        // projectRoot()
        let root = host.project_root.to_string_lossy().into_owned();
        obj.set(
            "projectRoot",
            Function::new(ctx.clone(), move || root.clone())?,
        )?;

        // registerSecret(val)
        let redactor = host.redactor.clone();
        obj.set(
            "registerSecret",
            Function::new(ctx.clone(), move |secret: String| {
                redactor.register(secret);
            })?,
        )?;

        Ok(obj)
    }
}

pub(crate) fn ingest_project_object<'js>(
    ctx: &Ctx<'js>,
    host: &HostContext,
    config: &Object<'js>,
) -> Result<()> {
    let mut project = host.evaluated_project.borrow().clone().unwrap_or(Project {
        format_version: FORMAT_VERSION,
        ..Project::default()
    });

    if let Ok(Some(context)) = config.get::<_, Option<String>>("context") {
        project.context = Some(context);
    }

    ingest_env_section(config, &mut project)?;
    ingest_dotenv_section(ctx, config, &mut project)?;
    ingest_path_section(config, &mut project)?;
    ingest_tools_and_vaults(ctx, config, &mut project)?;
    ingest_inventory_and_remotes(ctx, config, &mut project)?;

    if let Ok(Some(ws_obj)) = config.get::<_, Option<Object<'js>>>("workspace") {
        project.workspace = WorkspaceConfig {
            members: ws_obj.get("members").unwrap_or_default(),
            exclude: ws_obj.get("exclude").unwrap_or_default(),
        };
    }

    if let Ok(Some(tasks_obj)) = config.get::<_, Option<Object<'js>>>("tasks") {
        for prop in tasks_obj.props::<String, Object<'js>>() {
            let (name, task_obj) = prop?;
            let task_def = vael_mod_tasks::parse_task_object(
                ctx,
                &host.registered_task_handlers,
                &host.registered_hook_handlers,
                &name,
                &task_obj,
            )?;
            project.tasks.insert(name, task_def);
        }
    }

    if let Ok(Some(jobs_obj)) = config.get::<_, Option<Object<'js>>>("jobs") {
        for prop in jobs_obj.props::<String, Object<'js>>() {
            let (name, job_obj) = prop?;
            let job_def = vael_mod_tasks::parse_job_object(
                ctx,
                &host.registered_step_handlers,
                &host.registered_hook_handlers,
                &name,
                &job_obj,
            )?;
            project.jobs.insert(name, job_def);
        }
    }

    *host.evaluated_project.borrow_mut() = Some(project);
    Ok(())
}

fn ingest_env_section<'js>(config: &Object<'js>, project: &mut Project) -> Result<()> {
    let Ok(Some(env_obj)) = config.get::<_, Option<Object<'js>>>("env") else {
        return Ok(());
    };
    for prop in env_obj.props::<String, Value<'js>>() {
        let (k, val) = prop?;
        let (value, secret) = if let Some(s) = val.as_string() {
            (s.to_string()?, false)
        } else if let Some(b) = val.as_bool() {
            (b.to_string(), false)
        } else if let Some(n) = val.as_int() {
            (n.to_string(), false)
        } else if let Some(f) = val.as_float() {
            (f.to_string(), false)
        } else if let Some(detail) = val.as_object() {
            let value: String = detail.get("value").unwrap_or_default();
            let secret: bool = detail.get("secret").unwrap_or(false);
            (value, secret)
        } else {
            continue;
        };
        project.environment.push(EnvironmentEntry {
            key: k,
            value,
            source: SourceSpan::new("vaelenv.ts", 1, 1),
            secret,
        });
    }
    Ok(())
}

fn ingest_dotenv_section<'js>(
    ctx: &Ctx<'js>,
    config: &Object<'js>,
    project: &mut Project,
) -> Result<()> {
    let Ok(Some(dotenv_val)) = config.get::<_, Option<Value<'js>>>("dotenv") else {
        return Ok(());
    };
    let Some(arr) = dotenv_val.as_array() else {
        return Ok(());
    };
    for item in arr.iter::<Value<'js>>() {
        let item = item?;
        if let Some(path) = item.as_string() {
            project.dotenv.push(DotenvImport {
                path: path.to_string()?,
                required: true,
                filter: EntryFilter::always(),
                source: SourceSpan::new("vaelenv.ts", 1, 1),
            });
        } else if let Some(obj) = item.as_object() {
            let path: String = obj
                .get("path")
                .map_err(|_| throw_js_error(ctx, "VH_TS_CONFIG", "dotenv entry requires `path`"))?;
            let required: bool = obj.get::<_, Option<bool>>("required")?.unwrap_or(true);
            let os: Option<String> = obj.get("os").unwrap_or(None);
            let contexts: Vec<String> = obj.get("contexts").unwrap_or_default();
            project.dotenv.push(DotenvImport {
                path,
                required,
                filter: EntryFilter { os, contexts },
                source: SourceSpan::new("vaelenv.ts", 1, 1),
            });
        }
    }
    Ok(())
}

fn ingest_path_section<'js>(config: &Object<'js>, project: &mut Project) -> Result<()> {
    let Ok(Some(path_val)) = config.get::<_, Option<Value<'js>>>("path") else {
        return Ok(());
    };
    let Some(arr) = path_val.as_array() else {
        return Ok(());
    };
    for item in arr.iter::<Value<'js>>() {
        let item = item?;
        if let Some(s) = item.as_string() {
            project.path.push(PathOperation::Prepend {
                path: s.to_string()?,
                filter: EntryFilter::always(),
                source: SourceSpan::new("vaelenv.ts", 1, 1),
            });
        } else if let Some(obj) = item.as_object() {
            let os: Option<String> = obj.get("os").unwrap_or(None);
            let contexts: Vec<String> = obj.get("contexts").unwrap_or_default();
            let filter = EntryFilter { os, contexts };
            if let Ok(Some(p)) = obj.get::<_, Option<String>>("prepend") {
                project.path.push(PathOperation::Prepend {
                    path: p,
                    filter,
                    source: SourceSpan::new("vaelenv.ts", 1, 1),
                });
            } else if let Ok(Some(a)) = obj.get::<_, Option<String>>("append") {
                project.path.push(PathOperation::Append {
                    path: a,
                    filter,
                    source: SourceSpan::new("vaelenv.ts", 1, 1),
                });
            }
        }
    }
    Ok(())
}

fn js_value_to_json<'js>(
    ctx: &Ctx<'js>,
    val: &Value<'js>,
    depth: usize,
    nodes: &mut usize,
) -> Result<serde_json::Value> {
    if depth > vaelget_manifest::MAX_VALUE_DEPTH {
        return Err(throw_js_error(
            ctx,
            "VH117",
            "packages/tools configuration exceeds maximum nesting depth",
        ));
    }
    *nodes += 1;
    if *nodes > vaelget_manifest::MAX_VALUE_NODES {
        return Err(throw_js_error(
            ctx,
            "VH117",
            "packages/tools configuration exceeds maximum node count",
        ));
    }
    if val.is_null() {
        return Ok(serde_json::Value::Null);
    }
    if let Some(b) = val.as_bool() {
        return Ok(serde_json::Value::Bool(b));
    }
    if let Some(i) = val.as_int() {
        return Ok(serde_json::Value::Number(serde_json::Number::from(i)));
    }
    if let Some(f) = val.as_float() {
        let Some(num) = serde_json::Number::from_f64(f) else {
            return Err(throw_js_error(
                ctx,
                "VH117",
                "non-finite number in packages/tools configuration",
            ));
        };
        return Ok(serde_json::Value::Number(num));
    }
    if let Some(s) = val.as_string() {
        return Ok(serde_json::Value::String(s.to_string()?));
    }
    if let Some(arr) = val.as_array() {
        let mut out = Vec::with_capacity(arr.len());
        for item in arr.iter::<Value<'js>>() {
            let item = item?;
            if item.is_undefined() {
                return Err(throw_js_error(
                    ctx,
                    "VH117",
                    "undefined array element in packages/tools configuration",
                ));
            }
            out.push(js_value_to_json(ctx, &item, depth + 1, nodes)?);
        }
        return Ok(serde_json::Value::Array(out));
    }
    if let Some(obj) = val.as_object() {
        let mut map = serde_json::Map::new();
        for prop in obj.props::<String, Value<'js>>() {
            let (k, v) = prop?;
            if v.is_undefined() {
                continue;
            }
            map.insert(k, js_value_to_json(ctx, &v, depth + 1, nodes)?);
        }
        return Ok(serde_json::Value::Object(map));
    }
    Err(throw_js_error(
        ctx,
        "VH117",
        "unsupported value type in packages/tools configuration",
    ))
}

fn ingest_tools_and_vaults<'js>(
    ctx: &Ctx<'js>,
    config: &Object<'js>,
    project: &mut Project,
) -> Result<()> {
    ingest_packages_or_tools(ctx, config, project)?;

    if let Ok(Some(vaults_arr)) = config.get::<_, Option<rquickjs::Array<'js>>>("vaults") {
        for item in vaults_arr.iter::<Object<'js>>() {
            let item = item?;
            let name: String = item
                .get("name")
                .map_err(|_| throw_js_error(ctx, "VH_TS_CONFIG", "vault entry requires `name`"))?;
            let driver: String = item.get("driver").map_err(|_| {
                throw_js_error(ctx, "VH_TS_CONFIG", "vault entry requires `driver`")
            })?;
            let mut options = IndexMap::new();
            if let Ok(Some(opts_obj)) = item.get::<_, Option<Object<'js>>>("options") {
                for (k, v) in opts_obj.props::<String, String>().flatten() {
                    options.insert(k, v);
                }
            }
            project.vaults.push(VaultDeclaration {
                name,
                driver,
                path: item.get("path").unwrap_or(None),
                url: item.get("url").unwrap_or(None),
                identity: item.get("identity").unwrap_or(None),
                recipient: item.get("recipient").unwrap_or(None),
                options,
                source: SourceSpan::new("vaelenv.ts", 1, 1),
            });
        }
    }
    Ok(())
}

fn ingest_packages_or_tools<'js>(
    ctx: &Ctx<'js>,
    config: &Object<'js>,
    project: &mut Project,
) -> Result<()> {
    let packages_prop: Option<Value<'js>> = config.get("packages").ok();
    let tools_prop: Option<Value<'js>> = config.get("tools").ok();
    let has_packages = packages_prop.as_ref().is_some_and(|v| !v.is_undefined());
    let has_tools = tools_prop.as_ref().is_some_and(|v| !v.is_undefined());

    if has_packages && has_tools {
        return Err(throw_js_error(
            ctx,
            "VH102",
            "cannot specify both `packages` and `tools` in the same configuration",
        ));
    }

    if has_packages && let Some(pkg_val) = packages_prop {
        let mut nodes = 0usize;
        let json_val = js_value_to_json(ctx, &pkg_val, 1, &mut nodes)?;
        let parsed = vaelhearth_config::parse_packages_value(&json_val, "vaelenv.ts")
            .map_err(|d| throw_js_error(ctx, &d.code, &d.message))?;
        project.tools.extend(parsed);
        return Ok(());
    }

    let Some(tools_val) = tools_prop.filter(|v| !v.is_undefined()) else {
        return Ok(());
    };

    if let Some(tools_arr) = tools_val.as_array() {
        let mut nodes = 0usize;
        for item in tools_arr.iter::<Value<'js>>() {
            let item = item?;
            if js_tool_entry_uses_vaelget(&item)? {
                let json_item = js_value_to_json(ctx, &item, 1, &mut nodes)?;
                let parsed = vaelhearth_config::parse_packages_value(
                    &serde_json::Value::Array(vec![json_item]),
                    "vaelenv.ts",
                )
                .map_err(|d| throw_js_error(ctx, &d.code, &d.message))?;
                project.tools.extend(parsed);
            } else {
                project
                    .tools
                    .push(vael_mod_ospm::parse_tool_declaration_value(
                        ctx,
                        &item,
                        "vaelenv.ts",
                    )?);
            }
        }
    } else {
        let mut nodes = 0usize;
        let json_val = js_value_to_json(ctx, &tools_val, 1, &mut nodes)?;
        let parsed = vaelhearth_config::parse_tools_value(&json_val, "vaelenv.ts")
            .map_err(|d| throw_js_error(ctx, &d.code, &d.message))?;
        project.tools.extend(parsed);
    }
    Ok(())
}

fn js_tool_entry_uses_vaelget(item: &Value<'_>) -> Result<bool> {
    if let Some(s) = item.as_string() {
        let s = s.to_string()?;
        return Ok(vaelhearth_config::is_vaelget_tool_shorthand(&s));
    }
    if let Some(obj) = item.as_object() {
        return Ok(vaelhearth_config::is_vaelget_tool_object_with(|k| {
            obj.contains_key(k).unwrap_or(false)
        }));
    }
    Ok(false)
}

fn ingest_inventory_and_remotes<'js>(
    ctx: &Ctx<'js>,
    config: &Object<'js>,
    project: &mut Project,
) -> Result<()> {
    if let Ok(Some(inv_obj)) = config.get::<_, Option<Object<'js>>>("inventory") {
        if let Ok(Some(hosts_obj)) = inv_obj.get::<_, Option<Object<'js>>>("hosts") {
            for prop in hosts_obj.props::<String, Object<'js>>() {
                let (name, h) = prop?;
                let host: String = h.get("host").map_err(|_| {
                    throw_js_error(ctx, "VH_TS_CONFIG", "inventory host requires `host`")
                })?;
                let username: String = h.get("username").map_err(|_| {
                    throw_js_error(ctx, "VH_TS_CONFIG", "inventory host requires `username`")
                })?;
                let mut vars = IndexMap::new();
                if let Ok(Some(vars_obj)) = h.get::<_, Option<Object<'js>>>("vars") {
                    for (k, v) in vars_obj.props::<String, String>().flatten() {
                        vars.insert(k, v);
                    }
                }
                project.inventory.hosts.insert(
                    name.clone(),
                    InventoryHost {
                        name,
                        host,
                        port: h.get("port").unwrap_or(22),
                        username,
                        password: h.get("password").unwrap_or(None),
                        private_key: h
                            .get::<_, Option<String>>("privateKey")
                            .unwrap_or(None)
                            .or_else(|| h.get("private_key").unwrap_or(None)),
                        passphrase: h.get("passphrase").unwrap_or(None),
                        known_hosts: h
                            .get::<_, Option<String>>("knownHosts")
                            .unwrap_or(None)
                            .or_else(|| h.get("known_hosts").unwrap_or(None)),
                        host_key: h
                            .get::<_, Option<String>>("hostKey")
                            .unwrap_or(None)
                            .or_else(|| h.get("host_key").unwrap_or(None)),
                        agent: h.get("agent").unwrap_or(false),
                        groups: h.get("groups").unwrap_or_default(),
                        tags: h.get("tags").unwrap_or_default(),
                        vars,
                        source: SourceSpan::new("vaelenv.ts", 1, 1),
                    },
                );
            }
        }
        if let Ok(Some(groups_obj)) = inv_obj.get::<_, Option<Object<'js>>>("groups") {
            for prop in groups_obj.props::<String, Vec<String>>() {
                let (g, list) = prop?;
                project.inventory.groups.insert(g, list);
            }
        }
    }
    if let Ok(Some(rem_arr)) = config.get::<_, Option<rquickjs::Array<'js>>>("remotes") {
        for item in rem_arr.iter::<Object<'js>>() {
            let item = item?;
            let name: String = item
                .get("name")
                .map_err(|_| throw_js_error(ctx, "VH_TS_CONFIG", "remote entry requires `name`"))?;
            let url: String = item
                .get("url")
                .map_err(|_| throw_js_error(ctx, "VH_TS_CONFIG", "remote entry requires `url`"))?;
            let commit: String = item.get("commit").map_err(|_| {
                throw_js_error(ctx, "VH_TS_CONFIG", "remote entry requires `commit`")
            })?;
            project.remotes.push(RemoteModuleSpec {
                name,
                url,
                commit,
                subdir: item.get("subdir").unwrap_or(None),
                source: SourceSpan::new("vaelenv.ts", 1, 1),
            });
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use vaelhearth_core::ToolTarget;

    use crate::{VaelJsOptions, eval_config_file};

    #[test]
    fn define_config_and_default_export_parse_packages_and_reject_conflicts() {
        let dir = tempfile::tempdir().unwrap();
        let ts_path = dir.path().join(".vaelenv.ts");
        std::fs::write(
            &ts_path,
            r#"
import { defineConfig } from "vael:hearth";
export default defineConfig({
  packages: {
    "neotales/ripgrep": "14.1.0",
    "brew:jq": "*",
    "apt:curl": "latest",
  },
});
"#,
        )
        .unwrap();

        let eval = eval_config_file(&ts_path, VaelJsOptions::new(dir.path()))
            .expect(".vaelenv.ts packages must evaluate");
        assert_eq!(eval.project.tools.len(), 3);
        let jq = eval
            .project
            .tools
            .iter()
            .find(|t| t.id == "jq")
            .expect("jq present");
        assert_eq!(jq.provider.as_deref(), Some("brew"));
        assert_eq!(jq.target, Some(ToolTarget::User));
        let curl = eval
            .project
            .tools
            .iter()
            .find(|t| t.id == "curl")
            .expect("curl present");
        assert_eq!(curl.target, Some(ToolTarget::Host));
        assert_eq!(curl.version.as_deref(), Some("latest"));

        let default_export_path = dir.path().join("vaelenv.ts");
        std::fs::write(
            &default_export_path,
            r#"
export default {
  packages: ["neotales/ripgrep@14.1.0", { id: "neotales/scoop-tool", provider: "scoop", package: "bat" }],
};
"#,
        )
        .unwrap();
        let eval_def = eval_config_file(&default_export_path, VaelJsOptions::new(dir.path()))
            .expect("export default packages must evaluate");
        assert_eq!(eval_def.project.tools.len(), 2);
        assert_eq!(eval_def.project.tools[1].target, Some(ToolTarget::User));

        std::fs::write(
            &ts_path,
            r#"
import { defineConfig } from "vael:hearth";
export default defineConfig({
  packages: ["neotales/ripgrep"],
  tools: ["jq"],
});
"#,
        )
        .unwrap();
        let conflict = eval_config_file(&ts_path, VaelJsOptions::new(dir.path()))
            .expect_err("must reject both packages and tools");
        assert!(conflict.message.contains("VH102"), "got: {conflict:?}");

        std::fs::write(
            &ts_path,
            r#"
import { defineConfig } from "vael:hearth";
export default defineConfig({
  packages: [{ id: "neotales/curl", provider: "apt", scope: "project" }],
});
"#,
        )
        .unwrap();
        let bad_scope = eval_config_file(&ts_path, VaelJsOptions::new(dir.path()))
            .expect_err("must reject apt+project");
        assert!(bad_scope.message.contains("VH345"), "got: {bad_scope:?}");
    }
}
