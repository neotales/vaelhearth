//! `vael:vaults` host adapter backed by [`vael_mod_vaults`].

use std::rc::Rc;

use rquickjs::{Ctx, Object, Result};

use crate::host::{HostContext, HostModule};

pub struct VaultsModule;

impl HostModule for VaultsModule {
    fn specifier(&self) -> &'static str {
        vael_mod_vaults::SPECIFIER
    }

    fn exports(&self) -> &[&str] {
        vael_mod_vaults::EXPORTS
    }

    fn build_object<'js>(&self, ctx: &Ctx<'js>, host: &Rc<HostContext>) -> Result<Object<'js>> {
        vael_mod_vaults::build_vaults_object(
            ctx,
            host.vault_bridge.as_ref(),
            &host.policy,
            &host.redactor,
        )
    }
}
