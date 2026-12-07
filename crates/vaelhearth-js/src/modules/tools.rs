//! `vael:tools` host adapter backed by [`vael_mod_ospm`].

use std::rc::Rc;

use rquickjs::{Ctx, Object, Result};
use vaelhearth_core::{FORMAT_VERSION, Project};

use crate::host::{HostContext, HostModule};

pub struct ToolsModule;

impl HostModule for ToolsModule {
    fn specifier(&self) -> &'static str {
        vael_mod_ospm::SPECIFIER
    }

    fn exports(&self) -> &[&str] {
        vael_mod_ospm::EXPORTS
    }

    fn build_object<'js>(&self, ctx: &Ctx<'js>, host: &Rc<HostContext>) -> Result<Object<'js>> {
        let proj = Rc::clone(&host.evaluated_project);
        let on_require = Rc::new(move |decl| {
            let mut guard = proj.borrow_mut();
            let project = guard.get_or_insert_with(|| Project {
                format_version: FORMAT_VERSION,
                ..Project::default()
            });
            project.tools.push(decl);
        });
        let path_env = host.env.borrow().get("PATH").cloned();
        vael_mod_ospm::build_tools_object(
            ctx,
            host.tool_bridge.as_ref(),
            host.ospm_bridge.as_ref(),
            &host.policy,
            path_env,
            Some(on_require),
        )
    }
}
