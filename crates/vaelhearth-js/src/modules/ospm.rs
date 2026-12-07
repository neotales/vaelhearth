//! `vael:ospm` host adapter backed by [`vael_mod_ospm::ospm`].

use std::rc::Rc;

use rquickjs::{Ctx, Object, Result};

use crate::host::{HostContext, HostModule};

pub struct OspmModule;

impl HostModule for OspmModule {
    fn specifier(&self) -> &'static str {
        vael_mod_ospm::OSPM_SPECIFIER
    }

    fn exports(&self) -> &[&str] {
        vael_mod_ospm::OSPM_EXPORTS
    }

    fn build_object<'js>(&self, ctx: &Ctx<'js>, host: &Rc<HostContext>) -> Result<Object<'js>> {
        let path_env = host.env.borrow().get("PATH").cloned();
        vael_mod_ospm::build_ospm_object(ctx, host.ospm_bridge.as_ref(), &host.policy, path_env)
    }
}
