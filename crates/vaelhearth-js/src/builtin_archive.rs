//! `QuickJS` host binding for `vael:archive` backed by `vaeljs_std::archive`.
//!
//! Exposes the 8 synchronous exports matching `vaeljs-dts` `Profile::Lite`.

use std::path::{Path, PathBuf};
use std::rc::Rc;

use rquickjs::function::Opt;
use rquickjs::{Array, Ctx, Function, Object, Result, TypedArray, Value};
use vaelhearth_policy::Capability;
use vaeljs_std::archive::{
    self, ArchiveEntryKind, ArchiveError, ArchiveFormat, ArchiveLimits, CreateOptions,
    CreateSource, ExtractOptions, PackEntry, detect_format_from_bytes, detect_format_from_path,
};

use crate::host::{HostContext, throw_js_error};

/// Canonical synchronous exports of `vael:archive` (`Profile::Lite`).
pub const ARCHIVE_EXPORTS: &[&str] = &[
    "ArchiveError",
    "createSync",
    "detectFormat",
    "extractSync",
    "listSync",
    "packBytesSync",
    "readEntrySync",
    "unpackBytesSync",
];

fn resolve_host_path(root: &Path, raw: &str) -> PathBuf {
    let p = Path::new(raw);
    if p.is_absolute() {
        p.to_path_buf()
    } else {
        root.join(p)
    }
}

fn throw_type_error(ctx: &Ctx<'_>, msg: &str) -> rquickjs::Error {
    if let Ok(ctor) = ctx.eval::<Function<'_>, _>("(m) => new TypeError(m)")
        && let Ok(err) = ctor.call::<_, Value<'_>>((msg,))
    {
        return ctx.throw(err);
    }
    rquickjs::Exception::throw_message(ctx, msg)
}

fn ensure_archive_error_ctor<'js>(ctx: &Ctx<'js>) -> Result<Value<'js>> {
    ctx.eval(
        "(() => { const k = Symbol.for('vael.archive.ArchiveError'); if (!globalThis[k]) { globalThis[k] = class ArchiveError extends Error { constructor(code, message) { super(message); this.name = 'ArchiveError'; this.code = code; } }; } return globalThis[k]; })()",
    )
}

fn throw_archive_error(ctx: &Ctx<'_>, err: &ArchiveError) -> rquickjs::Error {
    let code = err.code().as_str();
    let msg = err.to_string();
    if let Ok(maker) = ctx.eval::<Function<'_>, _>(
        "(code, msg) => { const C = globalThis[Symbol.for('vael.archive.ArchiveError')]; return C ? new C(code, msg) : Object.assign(new Error(msg), { code }); }",
    ) && let Ok(js_err) = maker.call::<_, Value<'_>>((code, msg.as_str()))
    {
        return ctx.throw(js_err);
    }
    throw_js_error(ctx, code, &msg)
}

fn extract_uint8_bytes<'js>(ctx: &Ctx<'js>, val: &Value<'js>, label: &str) -> Result<Vec<u8>> {
    if TypedArray::<u8>::from_value(val.clone()).is_err() {
        return Err(throw_type_error(
            ctx,
            &format!("{label} must be a Uint8Array"),
        ));
    }
    let to_arr: Function<'js> = ctx.eval("Array.from")?;
    to_arr.call((val.clone(),))
}

fn extract_data_bytes<'js>(ctx: &Ctx<'js>, val: &Value<'js>, label: &str) -> Result<Vec<u8>> {
    if let Some(js_str) = val.as_string() {
        return Ok(js_str.to_string()?.into_bytes());
    }
    extract_uint8_bytes(ctx, val, label)
}

#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn parse_nonneg_u64(ctx: &Ctx<'_>, val: &Value<'_>, label: &str) -> Result<u64> {
    let Some(num) = val.as_number() else {
        return Err(throw_type_error(ctx, &format!("{label} must be a number")));
    };
    if !num.is_finite() || num < 0.0 || num.fract() != 0.0 || num > 9_007_199_254_740_991.0 {
        return Err(throw_type_error(
            ctx,
            &format!("{label} must be a non-negative integer"),
        ));
    }
    Ok(num as u64)
}

#[allow(clippy::cast_possible_truncation)]
fn parse_i32_level(ctx: &Ctx<'_>, val: &Value<'_>, label: &str) -> Result<i32> {
    let Some(num) = val.as_number() else {
        return Err(throw_type_error(ctx, &format!("{label} must be a number")));
    };
    if !num.is_finite()
        || num.fract() != 0.0
        || num < f64::from(i32::MIN)
        || num > f64::from(i32::MAX)
    {
        return Err(throw_type_error(
            ctx,
            &format!("{label} must be an integer"),
        ));
    }
    Ok(num as i32)
}

fn parse_optional_format(
    ctx: &Ctx<'_>,
    opts: Option<&Object<'_>>,
) -> Result<Option<ArchiveFormat>> {
    let Some(obj) = opts else {
        return Ok(None);
    };
    let val: Value<'_> = obj.get("format")?;
    if val.is_undefined() || val.is_null() {
        return Ok(None);
    }
    let Some(s) = val.as_string() else {
        return Err(throw_type_error(ctx, "options.format must be a string"));
    };
    ArchiveFormat::parse(&s.to_string()?)
        .map(Some)
        .map_err(|e| throw_archive_error(ctx, &e))
}

fn parse_limits(ctx: &Ctx<'_>, val: &Value<'_>) -> Result<ArchiveLimits> {
    let Some(obj) = val.as_object().filter(|_| !val.is_array()) else {
        return Err(throw_type_error(ctx, "options.limits must be an object"));
    };
    let mut limits = ArchiveLimits::default();
    let max_entries: Value<'_> = obj.get("maxEntries")?;
    if !max_entries.is_undefined() {
        let raw = parse_nonneg_u64(ctx, &max_entries, "limits.maxEntries")?;
        limits.max_entries = usize::try_from(raw).unwrap_or(usize::MAX);
    }
    let max_file: Value<'_> = obj.get("maxFileBytes")?;
    if !max_file.is_undefined() {
        limits.max_file_bytes = parse_nonneg_u64(ctx, &max_file, "limits.maxFileBytes")?;
    }
    let max_total: Value<'_> = obj.get("maxTotalBytes")?;
    if !max_total.is_undefined() {
        limits.max_total_bytes = parse_nonneg_u64(ctx, &max_total, "limits.maxTotalBytes")?;
    }
    let max_ratio: Value<'_> = obj.get("maxCompressionRatio")?;
    if !max_ratio.is_undefined() {
        let raw = parse_nonneg_u64(ctx, &max_ratio, "limits.maxCompressionRatio")?;
        limits.max_compression_ratio = u32::try_from(raw).unwrap_or(u32::MAX);
    }
    let max_path: Value<'_> = obj.get("maxPathLen")?;
    if !max_path.is_undefined() {
        let raw = parse_nonneg_u64(ctx, &max_path, "limits.maxPathLen")?;
        limits.max_path_len = usize::try_from(raw).unwrap_or(usize::MAX);
    }
    let max_depth: Value<'_> = obj.get("maxDepth")?;
    if !max_depth.is_undefined() {
        let raw = parse_nonneg_u64(ctx, &max_depth, "limits.maxDepth")?;
        limits.max_depth = usize::try_from(raw).unwrap_or(usize::MAX);
    }
    let allow_dup: Value<'_> = obj.get("allowDuplicateEntries")?;
    if !allow_dup.is_undefined() {
        limits.allow_duplicate_entries = allow_dup.as_bool().ok_or_else(|| {
            throw_type_error(ctx, "limits.allowDuplicateEntries must be a boolean")
        })?;
    }
    Ok(limits)
}

fn parse_unpack_options<'js>(
    ctx: &Ctx<'js>,
    opt: Option<Value<'js>>,
) -> Result<(Option<ArchiveFormat>, ArchiveLimits)> {
    let Some(val) = opt.filter(|v| !v.is_undefined() && !v.is_null()) else {
        return Ok((None, ArchiveLimits::default()));
    };
    let Some(obj) = val.as_object().filter(|_| !val.is_array()) else {
        return Err(throw_type_error(ctx, "options must be an object"));
    };
    let fmt = parse_optional_format(ctx, Some(obj))?;
    let lim_val: Value<'js> = obj.get("limits")?;
    let limits = if lim_val.is_undefined() || lim_val.is_null() {
        ArchiveLimits::default()
    } else {
        parse_limits(ctx, &lim_val)?
    };
    Ok((fmt, limits))
}

fn parse_pack_entries<'js>(ctx: &Ctx<'js>, entries_val: &Value<'js>) -> Result<Vec<PackEntry>> {
    let Some(arr) = entries_val.as_array() else {
        return Err(throw_type_error(ctx, "entries must be an array"));
    };
    let mut entries = Vec::with_capacity(arr.len());
    for item in arr.iter::<Value<'js>>() {
        let item = item?;
        let Some(rec) = item.as_object().filter(|_| !item.is_array()) else {
            return Err(throw_type_error(ctx, "each pack entry must be an object"));
        };
        let path_val: Value<'js> = rec.get("path")?;
        let Some(path_str) = path_val.as_string() else {
            return Err(throw_type_error(ctx, "entry.path must be a string"));
        };
        let path = path_str.to_string()?;
        let is_dir_val: Value<'js> = rec.get("isDir")?;
        let is_dir = if is_dir_val.is_undefined() {
            false
        } else {
            is_dir_val
                .as_bool()
                .ok_or_else(|| throw_type_error(ctx, "entry.isDir must be a boolean"))?
        };
        let data_val: Value<'js> = rec.get("data")?;
        let data = if data_val.is_undefined() || data_val.is_null() {
            Vec::new()
        } else {
            extract_data_bytes(ctx, &data_val, "entry.data")?
        };
        let mut entry = if is_dir {
            let mut d = PackEntry::dir(path);
            d.data = data;
            d
        } else {
            PackEntry::file(path, data)
        };
        let mode_val: Value<'js> = rec.get("mode")?;
        if !mode_val.is_undefined() {
            let m = parse_nonneg_u64(ctx, &mode_val, "entry.mode")?;
            entry.mode = Some(u32::try_from(m).unwrap_or(u32::MAX));
        }
        let mtime_val: Value<'js> = rec.get("mtime")?;
        if !mtime_val.is_undefined() {
            entry.mtime = Some(parse_nonneg_u64(ctx, &mtime_val, "entry.mtime")?);
        }
        entries.push(entry);
    }
    Ok(entries)
}

/// Builds the `vael:archive` module object (`Profile::Lite` synchronous surface).
///
/// # Errors
///
/// Returns a `QuickJS` error if creating exports or `ArchiveError` class fails.
pub fn build_archive_object<'js>(ctx: &Ctx<'js>, host: &Rc<HostContext>) -> Result<Object<'js>> {
    let obj = Object::new(ctx.clone())?;
    let err_ctor = ensure_archive_error_ctor(ctx)?;
    obj.set("ArchiveError", err_ctor)?;

    attach_in_memory_archive_fns(ctx, &obj)?;
    attach_disk_archive_fns(ctx, &obj, host)?;
    Ok(obj)
}

fn attach_in_memory_archive_fns<'js>(ctx: &Ctx<'js>, obj: &Object<'js>) -> Result<()> {
    obj.set(
        "detectFormat",
        Function::new(
            ctx.clone(),
            |ctx: Ctx<'js>, input: Value<'js>| -> Result<Option<String>> {
                if let Some(s) = input.as_string() {
                    let p = s.to_string()?;
                    return Ok(
                        detect_format_from_path(Path::new(&p)).map(|f| f.as_str().to_owned())
                    );
                }
                let bytes = extract_uint8_bytes(&ctx, &input, "input")?;
                Ok(detect_format_from_bytes(&bytes).map(|f| f.as_str().to_owned()))
            },
        )?,
    )?;

    obj.set(
        "packBytesSync",
        Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>,
                  entries_val: Value<'js>,
                  opts_val: Value<'js>|
                  -> Result<TypedArray<'js, u8>> {
                let entries = parse_pack_entries(&ctx, &entries_val)?;
                let Some(opts) = opts_val.as_object().filter(|_| !opts_val.is_array()) else {
                    return Err(throw_type_error(&ctx, "options must be an object"));
                };
                let format = parse_optional_format(&ctx, Some(opts))?
                    .ok_or_else(|| throw_type_error(&ctx, "options.format is required"))?;
                let lvl_val: Value<'js> = opts.get("level")?;
                let level = if lvl_val.is_undefined() {
                    None
                } else {
                    Some(parse_i32_level(&ctx, &lvl_val, "options.level")?)
                };
                let bytes = archive::pack_bytes(&entries, format, level)
                    .map_err(|e| throw_archive_error(&ctx, &e))?;
                TypedArray::new(ctx, bytes)
            },
        )?,
    )?;

    obj.set(
        "unpackBytesSync",
        Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>,
                  bytes_val: Value<'js>,
                  opts_opt: Opt<Value<'js>>|
                  -> Result<Array<'js>> {
                let bytes = extract_uint8_bytes(&ctx, &bytes_val, "archiveBytes")?;
                let (format, limits) = parse_unpack_options(&ctx, opts_opt.0)?;
                let unpacked = archive::unpack_bytes(&bytes, format, &limits)
                    .map_err(|e| throw_archive_error(&ctx, &e))?;
                let out = Array::new(ctx.clone())?;
                for (i, item) in unpacked.into_iter().enumerate() {
                    let rec = Object::new(ctx.clone())?;
                    rec.set("path", item.path)?;
                    rec.set("size", item.size)?;
                    rec.set("isDir", item.kind == ArchiveEntryKind::Directory)?;
                    rec.set("mode", item.mode)?;
                    rec.set("mtime", item.mtime)?;
                    rec.set("data", TypedArray::new(ctx.clone(), item.data)?)?;
                    out.set(i, rec)?;
                }
                Ok(out)
            },
        )?,
    )?;
    Ok(())
}

fn attach_disk_archive_fns<'js>(
    ctx: &Ctx<'js>,
    obj: &Object<'js>,
    host: &Rc<HostContext>,
) -> Result<()> {
    let root_list = host.project_root.clone();
    obj.set(
        "listSync",
        Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>, path: String, opts_opt: Opt<Value<'js>>| -> Result<Array<'js>> {
                let full = resolve_host_path(&root_list, &path);
                let (format, limits) = parse_unpack_options(&ctx, opts_opt.0)?;
                let items = archive::list_file(&full, format, &limits)
                    .map_err(|e| throw_archive_error(&ctx, &e))?;
                let out = Array::new(ctx.clone())?;
                for (i, item) in items.into_iter().enumerate() {
                    let rec = Object::new(ctx.clone())?;
                    rec.set("path", item.path)?;
                    rec.set("size", item.size)?;
                    rec.set("compressedSize", item.compressed_size)?;
                    rec.set("isDir", item.kind == ArchiveEntryKind::Directory)?;
                    rec.set("mode", item.mode)?;
                    rec.set("mtime", item.mtime)?;
                    out.set(i, rec)?;
                }
                Ok(out)
            },
        )?,
    )?;

    let root_read = host.project_root.clone();
    obj.set(
        "readEntrySync",
        Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>,
                  path: String,
                  entry_path: String,
                  opts_opt: Opt<Value<'js>>|
                  -> Result<TypedArray<'js, u8>> {
                let full = resolve_host_path(&root_read, &path);
                let (format, limits) = parse_unpack_options(&ctx, opts_opt.0)?;
                let bytes = archive::read_entry_file(&full, &entry_path, format, &limits)
                    .map_err(|e| throw_archive_error(&ctx, &e))?;
                TypedArray::new(ctx, bytes)
            },
        )?,
    )?;

    attach_extract_and_create_fns(ctx, obj, host)
}

fn parse_extract_options<'js>(ctx: &Ctx<'js>, opt: Option<Value<'js>>) -> Result<ExtractOptions> {
    let mut out = ExtractOptions::default();
    let Some(val) = opt.filter(|v| !v.is_undefined() && !v.is_null()) else {
        return Ok(out);
    };
    let Some(obj) = val.as_object().filter(|_| !val.is_array()) else {
        return Err(throw_type_error(ctx, "ExtractOptions must be an object"));
    };
    out.format = parse_optional_format(ctx, Some(obj))?;
    let lim_val: Value<'js> = obj.get("limits")?;
    if !lim_val.is_undefined() && !lim_val.is_null() {
        out.limits = parse_limits(ctx, &lim_val)?;
    }
    let ov_val: Value<'js> = obj.get("overwrite")?;
    if !ov_val.is_undefined() {
        out.overwrite = ov_val
            .as_bool()
            .ok_or_else(|| throw_type_error(ctx, "options.overwrite must be a boolean"))?;
    }
    let strip_val: Value<'js> = obj.get("stripComponents")?;
    if !strip_val.is_undefined() {
        let raw = parse_nonneg_u64(ctx, &strip_val, "options.stripComponents")?;
        out.strip_components = usize::try_from(raw).unwrap_or(usize::MAX);
    }
    let dup_val: Value<'js> = obj.get("allowDuplicateEntries")?;
    if !dup_val.is_undefined() {
        out.limits.allow_duplicate_entries = dup_val.as_bool().ok_or_else(|| {
            throw_type_error(ctx, "options.allowDuplicateEntries must be a boolean")
        })?;
    }
    Ok(out)
}

fn parse_create_options<'js>(ctx: &Ctx<'js>, opt: Option<Value<'js>>) -> Result<CreateOptions> {
    let mut out = CreateOptions::default();
    let Some(val) = opt.filter(|v| !v.is_undefined() && !v.is_null()) else {
        return Ok(out);
    };
    let Some(obj) = val.as_object().filter(|_| !val.is_array()) else {
        return Err(throw_type_error(ctx, "CreateOptions must be an object"));
    };
    out.format = parse_optional_format(ctx, Some(obj))?;
    let lvl_val: Value<'js> = obj.get("level")?;
    if !lvl_val.is_undefined() {
        out.level = Some(parse_i32_level(ctx, &lvl_val, "options.level")?);
    }
    let ov_val: Value<'js> = obj.get("overwrite")?;
    if !ov_val.is_undefined() {
        out.overwrite = ov_val
            .as_bool()
            .ok_or_else(|| throw_type_error(ctx, "options.overwrite must be a boolean"))?;
    }
    let sym_val: Value<'js> = obj.get("followSymlinks")?;
    if !sym_val.is_undefined() {
        out.follow_symlinks = sym_val
            .as_bool()
            .ok_or_else(|| throw_type_error(ctx, "options.followSymlinks must be a boolean"))?;
    }
    let lim_val: Value<'js> = obj.get("limits")?;
    if !lim_val.is_undefined() && !lim_val.is_null() {
        out.limits = parse_limits(ctx, &lim_val)?;
    }
    Ok(out)
}

fn parse_create_sources<'js>(
    ctx: &Ctx<'js>,
    root: &Path,
    val: &Value<'js>,
) -> Result<Vec<CreateSource>> {
    let Some(arr) = val.as_array() else {
        return Err(throw_type_error(ctx, "sources must be an array"));
    };
    let mut sources = Vec::with_capacity(arr.len());
    for item in arr.iter::<Value<'js>>() {
        let item = item?;
        if let Some(s) = item.as_string() {
            sources.push(CreateSource::new(resolve_host_path(root, &s.to_string()?)));
            continue;
        }
        let Some(rec) = item.as_object().filter(|_| !item.is_array()) else {
            return Err(throw_type_error(
                ctx,
                "each source must be a string or { path, archivePath? }",
            ));
        };
        let path_val: Value<'js> = rec.get("path")?;
        let Some(p_str) = path_val.as_string() else {
            return Err(throw_type_error(ctx, "source.path must be a string"));
        };
        let src_path = resolve_host_path(root, &p_str.to_string()?);
        let arch_val: Value<'js> = rec.get("archivePath")?;
        if let Some(a_str) = arch_val.as_string() {
            sources.push(CreateSource::with_archive_path(
                src_path,
                a_str.to_string()?,
            ));
        } else if arch_val.is_undefined() || arch_val.is_null() {
            sources.push(CreateSource::new(src_path));
        } else {
            return Err(throw_type_error(ctx, "source.archivePath must be a string"));
        }
    }
    Ok(sources)
}

fn attach_extract_and_create_fns<'js>(
    ctx: &Ctx<'js>,
    obj: &Object<'js>,
    host: &Rc<HostContext>,
) -> Result<()> {
    let h_ext = Rc::clone(host);
    obj.set(
        "extractSync",
        Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>,
                  archive_path: String,
                  dest_dir: String,
                  opts_opt: Opt<Value<'js>>|
                  -> Result<Object<'js>> {
                h_ext
                    .policy
                    .require(Capability::FsWrite, &dest_dir)
                    .map_err(|d| throw_js_error(&ctx, &d.code, &d.message))?;
                let opts = parse_extract_options(&ctx, opts_opt.0)?;
                let arch_full = resolve_host_path(&h_ext.project_root, &archive_path);
                let dest_full = resolve_host_path(&h_ext.project_root, &dest_dir);
                let res = archive::extract_file(&arch_full, &dest_full, &opts)
                    .map_err(|e| throw_archive_error(&ctx, &e))?;
                let out = Object::new(ctx)?;
                out.set("filesExtracted", res.files_extracted)?;
                out.set("dirsCreated", res.dirs_created)?;
                out.set("totalBytes", res.bytes_written)?;
                Ok(out)
            },
        )?,
    )?;

    let h_crt = Rc::clone(host);
    obj.set(
        "createSync",
        Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>,
                  dest_path: String,
                  sources_val: Value<'js>,
                  opts_opt: Opt<Value<'js>>|
                  -> Result<Object<'js>> {
                h_crt
                    .policy
                    .require(Capability::FsWrite, &dest_path)
                    .map_err(|d| throw_js_error(&ctx, &d.code, &d.message))?;
                let opts = parse_create_options(&ctx, opts_opt.0)?;
                let sources = parse_create_sources(&ctx, &h_crt.project_root, &sources_val)?;
                let dest_full = resolve_host_path(&h_crt.project_root, &dest_path);
                let res = archive::create_file(&dest_full, &sources, &opts)
                    .map_err(|e| throw_archive_error(&ctx, &e))?;
                let out = Object::new(ctx)?;
                out.set("path", dest_full.to_string_lossy().into_owned())?;
                out.set("entriesWritten", res.entries_written)?;
                out.set("archiveBytes", res.bytes_written)?;
                Ok(out)
            },
        )?,
    )?;
    Ok(())
}
