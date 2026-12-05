//! `vael:cron` host module: `validate`, `parse`, `next`, `schedules`.

use std::rc::Rc;

use rquickjs::function::Opt;
use rquickjs::{Array, Ctx, Function, Object, Result};
use vaelhearth_core::CronExpr;

use crate::host::{HostContext, HostModule, throw_js_error};

pub struct CronModule;

impl HostModule for CronModule {
    fn specifier(&self) -> &'static str {
        "vael:cron"
    }

    fn exports(&self) -> &[&str] {
        &["validate", "parse", "next", "schedules"]
    }

    fn build_object<'js>(&self, ctx: &Ctx<'js>, host: &Rc<HostContext>) -> Result<Object<'js>> {
        let obj = Object::new(ctx.clone())?;

        obj.set(
            "validate",
            Function::new(
                ctx.clone(),
                move |ctx: Ctx<'js>, expr: String| -> Result<Object<'js>> {
                    let out = Object::new(ctx)?;
                    match CronExpr::parse(&expr) {
                        Ok(_) => {
                            out.set("valid", true)?;
                            out.set("error", rquickjs::Null)?;
                        }
                        Err(err) => {
                            out.set("valid", false)?;
                            out.set("error", err.message)?;
                        }
                    }
                    Ok(out)
                },
            )?,
        )?;

        obj.set(
            "parse",
            Function::new(
                ctx.clone(),
                move |ctx: Ctx<'js>, expr: String| -> Result<Object<'js>> {
                    let parsed = CronExpr::parse(&expr)
                        .map_err(|d| throw_js_error(&ctx, &d.code, &d.message))?;
                    let out = Object::new(ctx)?;
                    out.set("raw", parsed.raw)?;
                    Ok(out)
                },
            )?,
        )?;

        obj.set(
            "next",
            Function::new(
                ctx.clone(),
                #[allow(clippy::cast_precision_loss)]
                move |ctx: Ctx<'js>,
                      expr: String,
                      count: Opt<usize>,
                      from_unix: Opt<i64>|
                      -> Result<Array<'js>> {
                    let parsed = CronExpr::parse(&expr)
                        .map_err(|d| throw_js_error(&ctx, &d.code, &d.message))?;
                    let base = from_unix.0.unwrap_or_else(current_unix_seconds);
                    let runs = parsed.next_runs(base, count.0.unwrap_or(5).min(100));
                    let arr = Array::new(ctx.clone())?;
                    for (idx, run) in runs.into_iter().enumerate() {
                        let item = Object::new(ctx.clone())?;
                        item.set("unixSeconds", run.unix_seconds as f64)?;
                        item.set("utc", run.utc_rfc3339)?;
                        arr.set(idx, item)?;
                    }
                    Ok(arr)
                },
            )?,
        )?;

        let schedules = host.schedules.clone();
        obj.set(
            "schedules",
            Function::new(ctx.clone(), move |ctx: Ctx<'js>| -> Result<Array<'js>> {
                let arr = Array::new(ctx.clone())?;
                for (idx, sched) in schedules.iter().enumerate() {
                    let item = Object::new(ctx.clone())?;
                    item.set("name", sched.name.as_str())?;
                    item.set("kind", sched.kind.as_str())?;
                    item.set("cron", sched.cron.as_str())?;
                    item.set("timezone", sched.timezone.as_deref())?;
                    item.set("enabled", sched.enabled)?;
                    arr.set(idx, item)?;
                }
                Ok(arr)
            })?,
        )?;

        Ok(obj)
    }
}

fn current_unix_seconds() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
}
