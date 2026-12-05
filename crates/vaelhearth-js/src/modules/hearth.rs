//! `vael:hearth` host module: `defineEnv`, `env`, `context`, `projectRoot`, `registerSecret`.

use std::rc::Rc;

use indexmap::IndexMap;
use rquickjs::{Ctx, Function, Object, Persistent, Result, Value};
use vaelhearth_core::{
    DotenvImport, EntryFilter, EnvironmentEntry, FORMAT_VERSION, InventoryHost, JobDefinition,
    PathOperation, Project, RemoteModuleSpec, ScheduleSpec, SourceSpan, StepDefinition, TaskAction,
    TaskDefinition, TaskHooks, ToolDeclaration, ToolScope, VaultDeclaration, WorkspaceConfig,
};

use crate::host::{HostContext, HostModule, throw_js_error};

pub struct HearthModule;

impl HostModule for HearthModule {
    fn specifier(&self) -> &'static str {
        "vael:hearth"
    }

    fn exports(&self) -> &[&str] {
        &[
            "defineEnv",
            "env",
            "context",
            "projectRoot",
            "registerSecret",
        ]
    }

    fn build_object<'js>(&self, ctx: &Ctx<'js>, host: &Rc<HostContext>) -> Result<Object<'js>> {
        let obj = Object::new(ctx.clone())?;

        // defineEnv(config)
        let host_def = Rc::clone(host);
        obj.set(
            "defineEnv",
            Function::new(
                ctx.clone(),
                move |ctx: Ctx<'js>, config: Object<'js>| -> Result<Object<'js>> {
                    ingest_project_object(&ctx, &host_def, &config)?;
                    Ok(config)
                },
            )?,
        )?;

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
            let task_def = parse_task_object(ctx, host, &name, &task_obj)?;
            project.tasks.insert(name, task_def);
        }
    }

    if let Ok(Some(jobs_obj)) = config.get::<_, Option<Object<'js>>>("jobs") {
        for prop in jobs_obj.props::<String, Object<'js>>() {
            let (name, job_obj) = prop?;
            let job_def = parse_job_object(ctx, host, &name, &job_obj)?;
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

fn ingest_tools_and_vaults<'js>(
    ctx: &Ctx<'js>,
    config: &Object<'js>,
    project: &mut Project,
) -> Result<()> {
    if let Ok(Some(tools_arr)) = config.get::<_, Option<rquickjs::Array<'js>>>("tools") {
        for item in tools_arr.iter::<Object<'js>>() {
            let item = item?;
            let id: String = item
                .get("id")
                .map_err(|_| throw_js_error(ctx, "VH_TS_CONFIG", "tool entry requires `id`"))?;
            let scope_str: Option<String> = item.get("scope").unwrap_or(None);
            let scope = match scope_str.as_deref() {
                Some("global") => ToolScope::Global,
                _ => ToolScope::Project,
            };
            project.tools.push(ToolDeclaration {
                id,
                version: item.get("version").unwrap_or(None),
                provider: item.get("provider").unwrap_or(None),
                url: item.get("url").unwrap_or(None),
                sha256: item.get("sha256").unwrap_or(None),
                binaries: item.get("binaries").unwrap_or_default(),
                scope,
                source: SourceSpan::new("vaelenv.ts", 1, 1),
            });
        }
    }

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

pub(crate) fn parse_task_object<'js>(
    ctx: &Ctx<'js>,
    host: &HostContext,
    name: &str,
    task_obj: &Object<'js>,
) -> Result<TaskDefinition> {
    let uses = task_obj
        .get::<_, Option<String>>("use")
        .unwrap_or(None)
        .or_else(|| task_obj.get::<_, Option<String>>("uses").unwrap_or(None));
    let run_val: Option<Value<'js>> = task_obj.get("run").unwrap_or(None);

    let mut js_handler = false;
    let mut run_str = None;
    if let Some(val) = run_val {
        if let Some(func) = val.as_function() {
            js_handler = true;
            let saved = Persistent::save(ctx, func.clone());
            host.registered_task_handlers
                .borrow_mut()
                .insert(name.to_owned(), saved);
        } else if let Some(s) = val.as_string() {
            run_str = Some(s.to_string()?);
        }
    }

    let mut env = IndexMap::new();
    if let Ok(Some(env_obj)) = task_obj.get::<_, Option<Object<'js>>>("env") {
        for (k, v) in env_obj.props::<String, String>().flatten() {
            env.insert(k, v);
        }
    }

    let action = if uses.is_some() || run_str.is_some() || js_handler || !env.is_empty() {
        Some(TaskAction {
            uses: if js_handler {
                Some("vaeljs".to_owned())
            } else {
                uses
            },
            run: run_str,
            args: task_obj.get("args").unwrap_or_default(),
            cwd: task_obj.get("cwd").unwrap_or(None),
            env,
            dotenv: Vec::new(),
            with: IndexMap::new(),
            js_handler,
        })
    } else {
        None
    };

    let before: Vec<String> = task_obj.get("before").unwrap_or_default();
    let after: Vec<String> = task_obj.get("after").unwrap_or_default();

    Ok(TaskDefinition {
        id: task_obj.get("id").unwrap_or(None),
        name: task_obj.get("name").unwrap_or(None),
        description: task_obj.get("description").unwrap_or(None),
        help: task_obj.get("help").unwrap_or(None),
        action,
        needs: task_obj.get("needs").unwrap_or_default(),
        hooks: TaskHooks { before, after },
        extends: task_obj.get("extends").unwrap_or(None),
        template: task_obj.get("template").unwrap_or(false),
        parameters: Vec::new(),
        outputs: IndexMap::new(),
        if_condition: task_obj.get("if").unwrap_or(None),
        force: task_obj.get("force").unwrap_or(None),
        timeout: task_obj.get::<_, Option<u64>>("timeout").unwrap_or(None),
        allow_failure: task_obj
            .get::<_, Option<bool>>("allowFailure")
            .unwrap_or(None)
            .or_else(|| {
                task_obj
                    .get::<_, Option<bool>>("allow_failure")
                    .unwrap_or(None)
            })
            .unwrap_or(false),
        schedule: parse_js_schedule(task_obj),
        capabilities: task_obj.get("capabilities").unwrap_or_default(),
        source: SourceSpan::new("vaelenv.ts", 1, 1),
    })
}

fn parse_js_schedule<'js>(obj: &Object<'js>) -> Option<ScheduleSpec> {
    let val: Value<'js> = obj
        .get::<_, Option<Value<'js>>>("schedule")
        .unwrap_or(None)
        .or_else(|| obj.get::<_, Option<Value<'js>>>("cron").unwrap_or(None))?;
    if let Some(s) = val.as_string() {
        let cron = s.to_string().ok()?;
        return Some(ScheduleSpec {
            cron,
            timezone: None,
            enabled: true,
            args: Vec::new(),
            env: IndexMap::new(),
            source: SourceSpan::new("vaelenv.ts", 1, 1),
        });
    }
    let detail = val.as_object()?;
    let cron: String = detail.get("cron").ok()?;
    let mut env = IndexMap::new();
    if let Ok(Some(env_obj)) = detail.get::<_, Option<Object<'js>>>("env") {
        for (k, v) in env_obj.props::<String, String>().flatten() {
            env.insert(k, v);
        }
    }
    Some(ScheduleSpec {
        cron,
        timezone: detail.get("timezone").unwrap_or(None),
        enabled: detail.get("enabled").unwrap_or(true),
        args: detail.get("args").unwrap_or_default(),
        env,
        source: SourceSpan::new("vaelenv.ts", 1, 1),
    })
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

pub(crate) fn parse_job_object<'js>(
    ctx: &Ctx<'js>,
    host: &HostContext,
    job_name: &str,
    job_obj: &Object<'js>,
) -> Result<JobDefinition> {
    let mut steps = Vec::new();
    if let Ok(Some(arr)) = job_obj.get::<_, Option<rquickjs::Array<'js>>>("steps") {
        for (idx, item) in arr.iter::<Value<'js>>().enumerate() {
            let item = item?;
            if let Some(task_name) = item.as_string() {
                steps.push(StepDefinition {
                    task: Some(task_name.to_string()?),
                    ..StepDefinition::default()
                });
            } else if let Some(s_obj) = item.as_object() {
                let step_id: Option<String> = s_obj.get("id").unwrap_or(None);
                let uses = s_obj
                    .get::<_, Option<String>>("use")
                    .unwrap_or(None)
                    .or_else(|| s_obj.get::<_, Option<String>>("uses").unwrap_or(None));
                let run_val: Option<Value<'js>> = s_obj.get("run").unwrap_or(None);
                let mut js_handler = false;
                let mut run_str = None;
                if let Some(val) = run_val {
                    if let Some(func) = val.as_function() {
                        js_handler = true;
                        let step_key = step_id
                            .clone()
                            .unwrap_or_else(|| format!("{job_name}:step:{}", idx + 1));
                        let saved = Persistent::save(ctx, func.clone());
                        host.registered_step_handlers
                            .borrow_mut()
                            .insert(step_key, saved);
                    } else if let Some(s) = val.as_string() {
                        run_str = Some(s.to_string()?);
                    }
                }
                let mut env = IndexMap::new();
                if let Ok(Some(env_obj)) = s_obj.get::<_, Option<Object<'js>>>("env") {
                    for (k, v) in env_obj.props::<String, String>().flatten() {
                        env.insert(k, v);
                    }
                }
                steps.push(StepDefinition {
                    id: step_id,
                    name: s_obj.get("name").unwrap_or(None),
                    task: s_obj.get("task").unwrap_or(None),
                    run: run_str,
                    uses: if js_handler {
                        Some("vaeljs".to_owned())
                    } else {
                        uses
                    },
                    env,
                    cwd: s_obj.get("cwd").unwrap_or(None),
                    if_condition: s_obj.get("if").unwrap_or(None),
                    force: s_obj.get("force").unwrap_or(None),
                    timeout: s_obj.get::<_, Option<u64>>("timeout").unwrap_or(None),
                    allow_failure: s_obj
                        .get::<_, Option<bool>>("allowFailure")
                        .unwrap_or(None)
                        .or_else(|| {
                            s_obj
                                .get::<_, Option<bool>>("allow_failure")
                                .unwrap_or(None)
                        })
                        .unwrap_or(false),
                    js_handler,
                });
            }
        }
    }

    let mut env = IndexMap::new();
    if let Ok(Some(env_obj)) = job_obj.get::<_, Option<Object<'js>>>("env") {
        for (k, v) in env_obj.props::<String, String>().flatten() {
            env.insert(k, v);
        }
    }

    Ok(JobDefinition {
        id: job_obj.get("id").unwrap_or(None),
        name: job_obj.get("name").unwrap_or(None),
        description: job_obj.get("description").unwrap_or(None),
        help: job_obj.get("help").unwrap_or(None),
        needs: job_obj.get("needs").unwrap_or_default(),
        steps,
        env,
        dotenv: Vec::new(),
        if_condition: job_obj.get("if").unwrap_or(None),
        cwd: job_obj.get("cwd").unwrap_or(None),
        schedule: parse_js_schedule(job_obj),
        source: SourceSpan::new("vaelenv.ts", 1, 1),
    })
}
