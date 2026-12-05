//! `vael:tasks` host module: `task`, `job`, `getInput`, `setOutput`, `getOutput`.

use std::rc::Rc;

use rquickjs::{Ctx, Function, Object, Result};
use vaelhearth_core::{FORMAT_VERSION, Project};

use crate::host::{HostContext, HostModule};
use crate::modules::hearth::{parse_job_object, parse_task_object};

pub struct TasksModule;

impl HostModule for TasksModule {
    fn specifier(&self) -> &'static str {
        "vael:tasks"
    }

    fn exports(&self) -> &[&str] {
        &["task", "job", "getInput", "setOutput", "getOutput"]
    }

    fn build_object<'js>(&self, ctx: &Ctx<'js>, host: &Rc<HostContext>) -> Result<Object<'js>> {
        let obj = Object::new(ctx.clone())?;

        let host_task = Rc::clone(host);
        obj.set(
            "task",
            Function::new(
                ctx.clone(),
                move |ctx: Ctx<'js>, name: String, def: Object<'js>| -> Result<()> {
                    let parsed = parse_task_object(&ctx, &host_task, &name, &def)?;
                    let mut guard = host_task.evaluated_project.borrow_mut();
                    let project = guard.get_or_insert_with(|| Project {
                        format_version: FORMAT_VERSION,
                        ..Project::default()
                    });
                    project.tasks.insert(name, parsed);
                    Ok(())
                },
            )?,
        )?;

        let host_job = Rc::clone(host);
        obj.set(
            "job",
            Function::new(
                ctx.clone(),
                move |ctx: Ctx<'js>, name: String, def: Object<'js>| -> Result<()> {
                    let parsed = parse_job_object(&ctx, &host_job, &name, &def)?;
                    let mut guard = host_job.evaluated_project.borrow_mut();
                    let project = guard.get_or_insert_with(|| Project {
                        format_version: FORMAT_VERSION,
                        ..Project::default()
                    });
                    project.jobs.insert(name, parsed);
                    Ok(())
                },
            )?,
        )?;

        let inputs = host.inputs.clone();
        obj.set(
            "getInput",
            Function::new(ctx.clone(), move |name: String| -> Option<String> {
                inputs.get(&name).cloned()
            })?,
        )?;

        let outputs_set = Rc::clone(&host.outputs);
        obj.set(
            "setOutput",
            Function::new(ctx.clone(), move |name: String, value: String| {
                outputs_set.borrow_mut().insert(name, value);
            })?,
        )?;

        let all_outputs = host.all_outputs.clone();
        obj.set(
            "getOutput",
            Function::new(
                ctx.clone(),
                move |task_name: String, key: String| -> Option<String> {
                    all_outputs
                        .get(&task_name)
                        .and_then(|map| map.get(&key))
                        .cloned()
                },
            )?,
        )?;

        Ok(obj)
    }
}
