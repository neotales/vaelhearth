//! `vael:tasks` host adapter backed by [`vael_mod_tasks`].

use std::rc::Rc;

use rquickjs::{Ctx, Object, Result};
use vael_mod_tasks::TasksModuleContext;

use crate::host::{HostContext, HostModule};

pub struct TasksModule;

impl HostModule for TasksModule {
    fn specifier(&self) -> &'static str {
        vael_mod_tasks::SPECIFIER
    }

    fn exports(&self) -> &[&str] {
        vael_mod_tasks::EXPORTS
    }

    fn build_object<'js>(&self, ctx: &Ctx<'js>, host: &Rc<HostContext>) -> Result<Object<'js>> {
        let mask_redactor = host.redactor.clone();
        let state = TasksModuleContext {
            evaluated_project: Rc::clone(&host.evaluated_project),
            task_handlers: Rc::clone(&host.registered_task_handlers),
            step_handlers: Rc::clone(&host.registered_step_handlers),
            hook_handlers: Rc::clone(&host.registered_hook_handlers),
            inputs: host.inputs.clone(),
            outputs: Rc::clone(&host.outputs),
            exported_env: Rc::clone(&host.exported_env),
            added_paths: Rc::clone(&host.added_paths),
            add_mask: Some(Rc::new(move |secret| mask_redactor.register(secret))),
            state_bridge: host.state_bridge.clone(),
            state_scope: host.state_scope.clone(),
            all_outputs: host.all_outputs.clone(),
        };
        vael_mod_tasks::build_tasks_object(ctx, &state)
    }
}
