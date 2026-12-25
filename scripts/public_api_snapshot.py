#!/usr/bin/env python3
"""Deterministic public API snapshot generator and CI guard for hwp2x.

Uses rustdoc JSON (`RUSTC_BOOTSTRAP=1 cargo rustdoc --lib -p hwp2x --no-default-features ...`)
with Python 3 stdlib only. Defensively handles rustdoc JSON schema differences across
Rust compiler versions without emitting unstable IDs, host paths, docstrings,
or std/blanket trait impls.
"""

from __future__ import annotations

import argparse
import difflib
import json
import os
import pathlib
import re
import subprocess
import sys
from typing import Any

ROOT = pathlib.Path(__file__).resolve().parent.parent
SNAPSHOT_PATH = ROOT / "docs" / "api" / "public-api.snapshot.txt"
FACADE_CRATE = "hwp2x"

DOC_HIDDEN_RE = re.compile(r"\bdoc\s*\([^)]*\bhidden\b")


def is_publishable(pkg: dict[str, Any]) -> bool:
    publish = pkg.get("publish")
    if publish is None:
        return True
    if isinstance(publish, list):
        return len(publish) > 0 and ("crates-io" in publish or len(publish) > 0)
    return bool(publish)


def has_lib_target(pkg: dict[str, Any]) -> bool:
    for target in pkg.get("targets", []):
        kinds = set(target.get("kind", []))
        if kinds & {"lib", "rlib", "cdylib", "proc-macro"}:
            return True
    return False


def lib_crate_name(pkg: dict[str, Any]) -> str:
    for target in pkg.get("targets", []):
        kinds = set(target.get("kind", []))
        if kinds & {"lib", "rlib", "cdylib", "proc-macro"}:
            return target["name"].replace("-", "_")
    return pkg["name"].replace("-", "_")


def load_publishable_lib_crates() -> tuple[pathlib.Path, list[tuple[str, str]]]:
    cmd = ["cargo", "metadata", "--no-deps", "--format-version", "1"]
    if (ROOT / "Cargo.lock").is_file():
        cmd.insert(2, "--locked")
    proc = subprocess.run(
        cmd,
        cwd=ROOT,
        check=True,
        capture_output=True,
        text=True,
    )
    meta = json.loads(proc.stdout)
    target_dir = pathlib.Path(meta["target_directory"])
    workspace_ids = set(meta.get("workspace_members", []))
    crates: list[tuple[str, str]] = []
    for pkg in meta.get("packages", []):
        if pkg["id"] not in workspace_ids:
            continue
        if not is_publishable(pkg) or not has_lib_target(pkg):
            continue
        crates.append((pkg["name"], lib_crate_name(pkg)))

    crates.sort(key=lambda pair: (0 if pair[0] == FACADE_CRATE else 1, pair[0]))
    if not crates:
        raise RuntimeError("no publishable library crates found in workspace")
    return target_dir, crates


def _attr_matches_doc_hidden(attr: Any) -> bool:
    if isinstance(attr, str):
        return bool(DOC_HIDDEN_RE.search(attr)) or attr.strip() == "doc(hidden)"
    if isinstance(attr, dict):
        if "other" in attr and isinstance(attr["other"], str):
            if DOC_HIDDEN_RE.search(attr["other"]):
                return True
        if "doc" in attr:
            val = attr["doc"]
            if val == "hidden" or (isinstance(val, dict) and val.get("hidden")):
                return True
            if isinstance(val, list) and any(
                _attr_matches_doc_hidden(x) or x == "hidden" for x in val
            ):
                return True
        for k, v in attr.items():
            if k == "hidden" and v:
                return True
            if isinstance(v, (dict, list)) and _attr_matches_doc_hidden(v):
                return True
    if isinstance(attr, list):
        return any(_attr_matches_doc_hidden(x) for x in attr)
    return False


def is_doc_hidden(attrs: Any) -> bool:
    if not attrs:
        return False
    return any(_attr_matches_doc_hidden(a) for a in attrs)


def _attr_matches_non_exhaustive(attr: Any) -> bool:
    if isinstance(attr, str):
        return "non_exhaustive" in attr
    if isinstance(attr, dict):
        if "non_exhaustive" in attr:
            return True
        other = attr.get("other")
        if isinstance(other, str) and "non_exhaustive" in other:
            return True
        return any(
            _attr_matches_non_exhaustive(v)
            for v in attr.values()
            if isinstance(v, (dict, list))
        )
    if isinstance(attr, list):
        return any(_attr_matches_non_exhaustive(x) for x in attr)
    return False


def is_non_exhaustive(attrs: Any) -> bool:
    if not attrs:
        return False
    return any(_attr_matches_non_exhaustive(a) for a in attrs)


def format_abi(abi: Any) -> str:
    if abi is None or abi == "Rust":
        return ""
    if isinstance(abi, str):
        return f'extern "{abi}" '
    if isinstance(abi, dict):
        key = next(iter(abi.keys()), "")
        val = abi.get(key)
        if isinstance(val, dict) and val.get("unwind"):
            return f'extern "{key}-unwind" '
        if key == "Other" and isinstance(val, str):
            return f'extern "{val}" '
        return f'extern "{key}" '
    return ""


def format_fn_header(fn_data: dict[str, Any]) -> str:
    header = fn_data.get("header") or {}
    parts: list[str] = []
    if header.get("is_const"):
        parts.append("const")
    if header.get("is_async"):
        parts.append("async")
    if header.get("is_unsafe"):
        parts.append("unsafe")
    abi_str = format_abi(header.get("abi"))
    prefix = " ".join(parts)
    if prefix:
        prefix += " "
    return prefix + abi_str


def format_generic_arg(arg: Any) -> str:
    if isinstance(arg, str):
        return arg
    if not isinstance(arg, dict):
        return str(arg)
    if "lifetime" in arg:
        return str(arg["lifetime"])
    if "type" in arg:
        return format_type(arg["type"])
    if "const" in arg:
        c = arg["const"]
        if isinstance(c, dict):
            return str(c.get("expr") or c.get("value") or "_")
        return str(c)
    if "infer" in arg:
        return "_"
    return str(arg)


def format_assoc_constraint(c: dict[str, Any]) -> str:
    name = c.get("name", "")
    args = format_generic_args(c.get("args"))
    binding = c.get("binding")
    if isinstance(binding, dict):
        if "equality" in binding:
            eq = binding["equality"]
            if isinstance(eq, dict) and "type" in eq:
                return f"{name}{args} = {format_type(eq['type'])}"
            if isinstance(eq, dict) and "constant" in eq:
                cv = eq["constant"]
                val = cv.get("expr") if isinstance(cv, dict) else str(cv)
                return f"{name}{args} = {val}"
            return f"{name}{args} = {format_generic_arg(eq)}"
        if "constraint" in binding:
            bounds = format_generic_bounds(binding["constraint"])
            return f"{name}{args}: {bounds}"
    return f"{name}{args}"


def format_generic_args(args: Any) -> str:
    if not args:
        return ""
    if isinstance(args, dict):
        if "angle_bracketed" in args:
            ab = args["angle_bracketed"] or {}
            items = [format_generic_arg(a) for a in ab.get("args", [])]
            for c in ab.get("constraints", []):
                items.append(format_assoc_constraint(c))
            for b in ab.get("bindings", []):
                items.append(format_assoc_constraint(b))
            return f"<{', '.join(items)}>" if items else ""
        if "parenthesized" in args:
            par = args["parenthesized"] or {}
            ins = ", ".join(format_type(t) for t in par.get("inputs", []))
            out = par.get("output")
            if out is not None:
                return f"({ins}) -> {format_type(out)}"
            return f"({ins})"
        if "return_type_notation" in args:
            return "(..)"
    return ""


def format_path(path_obj: dict[str, Any]) -> str:
    raw = str(path_obj.get("path") or path_obj.get("name") or "")
    args = format_generic_args(path_obj.get("args"))
    return f"{raw}{args}"


def format_generic_bound(bound: Any) -> str:
    if isinstance(bound, str):
        return bound
    if not isinstance(bound, dict):
        return str(bound)
    if "trait_bound" in bound:
        tb = bound["trait_bound"]
        gp = tb.get("generic_params") or []
        hrtb = f"for<{', '.join(format_generic_param(p) for p in gp)}> " if gp else ""
        mod = tb.get("modifier")
        mod_prefix = ""
        if mod == "maybe":
            mod_prefix = "?"
        elif mod == "maybe_const":
            mod_prefix = "~const "
        return f"{hrtb}{mod_prefix}{format_path(tb['trait'])}"
    if "outlives" in bound:
        return str(bound["outlives"])
    if "use" in bound:
        uses = ", ".join(str(u) for u in (bound["use"] or []))
        return f"use<{uses}>"
    return str(bound)


def format_generic_bounds(bounds: Any) -> str:
    if not bounds:
        return ""
    return " + ".join(format_generic_bound(b) for b in bounds)


def format_generic_param(param: dict[str, Any]) -> str:
    name = param.get("name", "")
    kind = param.get("kind") or {}
    if isinstance(kind, dict):
        if "lifetime" in kind:
            outlives = kind["lifetime"].get("outlives") or []
            if outlives:
                return f"{name}: {' + '.join(outlives)}"
            return name
        if "type" in kind:
            td = kind["type"]
            if td.get("is_synthetic"):
                return ""
            bounds = format_generic_bounds(td.get("bounds"))
            default = td.get("default")
            res = f"{name}: {bounds}" if bounds else name
            if default is not None:
                res += f" = {format_type(default)}"
            return res
        if "const" in kind:
            cd = kind["const"]
            res = f"const {name}: {format_type(cd['type'])}"
            if cd.get("default") is not None:
                res += f" = {cd['default']}"
            return res
    return name


def format_generics(generics: Any) -> str:
    if not isinstance(generics, dict):
        return ""
    params = [format_generic_param(p) for p in generics.get("params", [])]
    params = [p for p in params if p]
    return f"<{', '.join(params)}>" if params else ""


def format_where_predicates(generics: Any) -> str:
    if not isinstance(generics, dict):
        return ""
    preds: list[str] = []
    for pred in generics.get("where_predicates", []):
        if not isinstance(pred, dict):
            continue
        if "bound_predicate" in pred:
            bp = pred["bound_predicate"]
            gp = bp.get("generic_params") or []
            hrtb = (
                f"for<{', '.join(format_generic_param(p) for p in gp)}> " if gp else ""
            )
            ty = format_type(bp["type"])
            b = format_generic_bounds(bp.get("bounds"))
            preds.append(f"{hrtb}{ty}: {b}")
        elif "lifetime_predicate" in pred:
            lp = pred["lifetime_predicate"]
            preds.append(f"{lp['lifetime']}: {' + '.join(lp.get('outlives', []))}")
        elif "eq_predicate" in pred:
            ep = pred["eq_predicate"]
            preds.append(f"{format_type(ep['lhs'])} = {format_generic_arg(ep['rhs'])}")
    return f" where {', '.join(preds)}" if preds else ""


def format_type(ty: Any) -> str:
    if ty is None:
        return "()"
    if isinstance(ty, str):
        if ty == "infer":
            return "_"
        return ty
    if not isinstance(ty, dict):
        return str(ty)
    if "primitive" in ty:
        return str(ty["primitive"])
    if "generic" in ty:
        return str(ty["generic"])
    if "resolved_path" in ty:
        return format_path(ty["resolved_path"])
    if "borrowed_ref" in ty:
        br = ty["borrowed_ref"]
        lt = f"{br['lifetime']} " if br.get("lifetime") else ""
        mut = "mut " if br.get("is_mutable") else ""
        return f"&{lt}{mut}{format_type(br['type'])}"
    if "raw_pointer" in ty:
        rp = ty["raw_pointer"]
        mut = "mut" if rp.get("is_mutable") else "const"
        return f"*{mut} {format_type(rp['type'])}"
    if "slice" in ty:
        return f"[{format_type(ty['slice'])}]"
    if "array" in ty:
        arr = ty["array"]
        return f"[{format_type(arr['type'])}; {arr['len']}]"
    if "tuple" in ty:
        elems = [format_type(e) for e in ty["tuple"]]
        if len(elems) == 1:
            return f"({elems[0]},)"
        return f"({', '.join(elems)})"
    if "dyn_trait" in ty:
        dt = ty["dyn_trait"]
        traits = []
        for pt in dt.get("traits", []):
            gp = pt.get("generic_params") or []
            hrtb = (
                f"for<{', '.join(format_generic_param(p) for p in gp)}> " if gp else ""
            )
            traits.append(f"{hrtb}{format_path(pt['trait'])}")
        if dt.get("lifetime"):
            traits.append(str(dt["lifetime"]))
        return f"dyn {' + '.join(traits)}"
    if "impl_trait" in ty:
        return f"impl {format_generic_bounds(ty['impl_trait'])}"
    if "qualified_path" in ty:
        qp = ty["qualified_path"]
        self_ty = format_type(qp["self_type"])
        trait = qp.get("trait")
        args = format_generic_args(qp.get("args"))
        if trait:
            return f"<{self_ty} as {format_path(trait)}>::{qp['name']}{args}"
        return f"{self_ty}::{qp['name']}{args}"
    if "function_pointer" in ty:
        fp = ty["function_pointer"]
        gp = fp.get("generic_params") or []
        hrtb = f"for<{', '.join(format_generic_param(p) for p in gp)}> " if gp else ""
        hdr = format_fn_header(fp)
        sig = fp.get("sig") or fp.get("decl") or {}
        ins = ", ".join(
            f"{name}: {format_type(t)}" if name else format_type(t)
            for name, t in sig.get("inputs", [])
        )
        out = sig.get("output")
        ret = f" -> {format_type(out)}" if out is not None else ""
        return f"{hrtb}{hdr}fn({ins}){ret}"
    if "pat" in ty:
        pat = ty["pat"]
        return f"{format_type(pat.get('type'))}"
    if "infer" in ty:
        return "_"
    return str(ty)


def format_fn_input(name: str, ty: Any) -> str:
    if name == "self":
        if isinstance(ty, dict):
            if ty.get("generic") == "Self":
                return "self"
            if "borrowed_ref" in ty:
                br = ty["borrowed_ref"]
                inner = br.get("type")
                if isinstance(inner, dict) and inner.get("generic") == "Self":
                    lt = f"{br['lifetime']} " if br.get("lifetime") else ""
                    mut = "mut " if br.get("is_mutable") else ""
                    return f"&{lt}{mut}self"
    return f"{name}: {format_type(ty)}"


def format_fn_sig(display_name: str, fn_data: dict[str, Any]) -> str:
    gen_str = format_generics(fn_data.get("generics"))
    sig = fn_data.get("sig") or fn_data.get("decl") or {}
    inputs = [format_fn_input(n, t) for n, t in sig.get("inputs", [])]
    if sig.get("is_c_variadic") or sig.get("c_variadic"):
        inputs.append("...")
    out = sig.get("output")
    ret = f" -> {format_type(out)}" if out is not None else ""
    where_str = format_where_predicates(fn_data.get("generics"))
    return f"{display_name}{gen_str}({', '.join(inputs)}){ret}{where_str}"


def collect_inherent_impls(
    item_path: str,
    impl_ids: list[Any],
    index: dict[str, Any],
    lines: list[str],
) -> None:
    for impl_id in impl_ids:
        iitem = index.get(str(impl_id))
        if not iitem or iitem.get("crate_id") != 0:
            continue
        if is_doc_hidden(iitem.get("attrs")):
            continue
        idata = (iitem.get("inner") or {}).get("impl")
        if not isinstance(idata, dict):
            continue
        if idata.get("trait") is not None:
            continue
        if idata.get("is_synthetic") or idata.get("blanket_impl") is not None:
            continue
        for mid in idata.get("items", []):
            mitem = index.get(str(mid))
            if not mitem or mitem.get("visibility") != "public":
                continue
            if is_doc_hidden(mitem.get("attrs")):
                continue
            minner = mitem.get("inner") or {}
            mname = mitem.get("name", "")
            if "function" in minner:
                fn_data = minner["function"]
                hdr = format_fn_header(fn_data)
                lines.append(f"pub {hdr}fn {item_path}::{format_fn_sig(mname, fn_data)}")
            elif "assoc_const" in minner:
                ac = minner["assoc_const"]
                lines.append(f"pub const {item_path}::{mname}: {format_type(ac['type'])}")
            elif "assoc_type" in minner:
                at = minner["assoc_type"]
                at_def = f" = {format_type(at['type'])}" if at.get("type") is not None else ""
                lines.append(f"pub type {item_path}::{mname}{at_def}")


def emit_item(
    item_id: str,
    item_path: str,
    crate_ident: str,
    index: dict[str, Any],
    visited: set[tuple[str, str]],
    lines: list[str],
) -> None:
    visit_key = (item_id, item_path)
    if visit_key in visited:
        return
    visited.add(visit_key)

    child = index.get(item_id)
    if not child:
        return
    if child.get("crate_id") != 0:
        return
    if is_doc_hidden(child.get("attrs")):
        return

    inner = child.get("inner") or {}
    if not isinstance(inner, dict) or not inner:
        return

    if "module" in inner:
        sub_mod = inner["module"]
        if sub_mod.get("is_stripped"):
            return
        lines.append(f"pub mod {item_path}")
        walk_module(item_id, item_path, crate_ident, index, visited, lines)
        return

    if "use" in inner or "import" in inner:
        u = inner.get("use") or inner.get("import")
        expand_use(u, item_path.rsplit("::", 1)[0], crate_ident, index, visited, lines)
        return

    if "struct" in inner:
        s = inner["struct"]
        ne = "#[non_exhaustive] " if is_non_exhaustive(child.get("attrs")) else ""
        gen_str = format_generics(s.get("generics"))
        where_str = format_where_predicates(s.get("generics"))
        kind = s.get("kind")
        if kind == "unit":
            lines.append(f"{ne}pub struct {item_path}{gen_str}{where_str}")
        elif isinstance(kind, dict) and "tuple" in kind:
            parts: list[str] = []
            for fid in kind["tuple"]:
                if fid is None:
                    parts.append("_")
                    continue
                fitem = index.get(str(fid))
                if (
                    fitem
                    and fitem.get("visibility") == "public"
                    and not is_doc_hidden(fitem.get("attrs"))
                ):
                    parts.append(f"pub {format_type(fitem['inner']['struct_field'])}")
                else:
                    parts.append("_")
            lines.append(
                f"{ne}pub struct {item_path}{gen_str}({', '.join(parts)}){where_str}"
            )
        elif isinstance(kind, dict) and "plain" in kind:
            plain = kind["plain"]
            priv_note = " /* private fields */" if plain.get("has_stripped_fields") else ""
            lines.append(f"{ne}pub struct {item_path}{gen_str}{where_str}{priv_note}")
            for fid in plain.get("fields", []):
                fitem = index.get(str(fid))
                if (
                    fitem
                    and fitem.get("visibility") == "public"
                    and not is_doc_hidden(fitem.get("attrs"))
                ):
                    ft = format_type(fitem["inner"]["struct_field"])
                    lines.append(f"pub field {item_path}::{fitem['name']}: {ft}")
        else:
            lines.append(f"{ne}pub struct {item_path}{gen_str}{where_str}")
        collect_inherent_impls(item_path, s.get("impls", []), index, lines)
        return

    if "enum" in inner:
        e = inner["enum"]
        ne = "#[non_exhaustive] " if is_non_exhaustive(child.get("attrs")) else ""
        gen_str = format_generics(e.get("generics"))
        where_str = format_where_predicates(e.get("generics"))
        lines.append(f"{ne}pub enum {item_path}{gen_str}{where_str}")
        for vid in e.get("variants", []):
            vitem = index.get(str(vid))
            if not vitem or is_doc_hidden(vitem.get("attrs")):
                continue
            vne = "#[non_exhaustive] " if is_non_exhaustive(vitem.get("attrs")) else ""
            vname = vitem.get("name", "")
            vdata = (vitem.get("inner") or {}).get("variant") or {}
            vk = vdata.get("kind")
            if vk == "plain":
                lines.append(f"{vne}pub variant {item_path}::{vname}")
            elif isinstance(vk, dict) and "tuple" in vk:
                tparts: list[str] = []
                for fid in vk["tuple"]:
                    if fid is None:
                        tparts.append("_")
                        continue
                    fitem = index.get(str(fid))
                    if fitem and not is_doc_hidden(fitem.get("attrs")):
                        tparts.append(format_type(fitem["inner"]["struct_field"]))
                    else:
                        tparts.append("_")
                lines.append(
                    f"{vne}pub variant {item_path}::{vname}({', '.join(tparts)})"
                )
            elif isinstance(vk, dict) and "struct" in vk:
                sdata = vk["struct"]
                fparts: list[tuple[str, str]] = []
                for fid in sdata.get("fields", []):
                    fitem = index.get(str(fid))
                    if fitem and not is_doc_hidden(fitem.get("attrs")):
                        fparts.append(
                            (fitem["name"], format_type(fitem["inner"]["struct_field"]))
                        )
                fparts.sort(key=lambda pair: pair[0])
                rendered = ", ".join(f"{fn}: {ft}" for fn, ft in fparts)
                lines.append(
                    f"{vne}pub variant {item_path}::{vname} {{ {rendered} }}"
                )
            else:
                lines.append(f"{vne}pub variant {item_path}::{vname}")
        collect_inherent_impls(item_path, e.get("impls", []), index, lines)
        return

    if "trait" in inner:
        t = inner["trait"]
        unsafe_kw = "unsafe " if t.get("is_unsafe") else ""
        auto_kw = "auto " if t.get("is_auto") else ""
        gen_str = format_generics(t.get("generics"))
        bounds = format_generic_bounds(t.get("bounds"))
        colon_bounds = f": {bounds}" if bounds else ""
        where_str = format_where_predicates(t.get("generics"))
        lines.append(
            f"pub {unsafe_kw}{auto_kw}trait {item_path}{gen_str}{colon_bounds}{where_str}"
        )
        for tid in t.get("items", []):
            titem = index.get(str(tid))
            if not titem or is_doc_hidden(titem.get("attrs")):
                continue
            tinner = titem.get("inner") or {}
            tname = titem.get("name", "")
            if "function" in tinner:
                fn_data = tinner["function"]
                hdr = format_fn_header(fn_data)
                lines.append(
                    f"pub trait {hdr}fn {item_path}::{format_fn_sig(tname, fn_data)}"
                )
            elif "assoc_type" in tinner:
                at = tinner["assoc_type"]
                at_bounds = format_generic_bounds(at.get("bounds"))
                at_b = f": {at_bounds}" if at_bounds else ""
                at_def = (
                    f" = {format_type(at['type'])}" if at.get("type") is not None else ""
                )
                lines.append(f"pub trait type {item_path}::{tname}{at_b}{at_def}")
            elif "assoc_const" in tinner:
                ac = tinner["assoc_const"]
                lines.append(
                    f"pub trait const {item_path}::{tname}: {format_type(ac['type'])}"
                )
        return

    if "function" in inner:
        fn_data = inner["function"]
        hdr = format_fn_header(fn_data)
        lines.append(f"pub {hdr}fn {format_fn_sig(item_path, fn_data)}")
        return

    if "type_alias" in inner:
        ta = inner["type_alias"]
        gen_str = format_generics(ta.get("generics"))
        where_str = format_where_predicates(ta.get("generics"))
        lines.append(
            f"pub type {item_path}{gen_str}{where_str} = {format_type(ta['type'])}"
        )
        return

    if "constant" in inner:
        c = inner["constant"]
        lines.append(f"pub const {item_path}: {format_type(c['type'])}")
        return

    if "static" in inner:
        st = inner["static"]
        mut_kw = "mut " if st.get("is_mutable") else ""
        lines.append(f"pub static {mut_kw}{item_path}: {format_type(st['type'])}")
        return

    if "union" in inner:
        u = inner["union"]
        gen_str = format_generics(u.get("generics"))
        where_str = format_where_predicates(u.get("generics"))
        lines.append(f"pub union {item_path}{gen_str}{where_str}")
        collect_inherent_impls(item_path, u.get("impls", []), index, lines)
        return

    if "macro" in inner or "proc_macro" in inner:
        lines.append(f"pub macro {item_path}!")
        return


def expand_use(
    u: dict[str, Any],
    path_prefix: str,
    crate_ident: str,
    index: dict[str, Any],
    visited: set[tuple[str, str]],
    lines: list[str],
) -> None:
    source = str(u.get("source") or "")
    name = str(u.get("name") or "")
    is_glob = bool(u.get("is_glob", False))
    target_id = u.get("id")
    target = index.get(str(target_id)) if target_id is not None else None

    if target and target.get("crate_id") == 0 and not is_doc_hidden(target.get("attrs")):
        tinner = target.get("inner") or {}
        if is_glob:
            if "module" in tinner:
                walk_module(str(target_id), path_prefix, crate_ident, index, visited, lines)
                return
            if "enum" in tinner:
                for vid in tinner["enum"].get("variants", []):
                    vitem = index.get(str(vid))
                    if vitem and not is_doc_hidden(vitem.get("attrs")):
                        vname = vitem.get("name", "")
                        lines.append(f"pub variant {path_prefix}::{vname}")
                return
        else:
            reexport_name = name or str(target.get("name") or "")
            if reexport_name:
                emit_item(
                    str(target_id),
                    f"{path_prefix}::{reexport_name}",
                    crate_ident,
                    index,
                    visited,
                    lines,
                )
                return

    scope_prefix = "" if path_prefix == crate_ident else f"{path_prefix}: "
    if is_glob:
        lines.append(f"{scope_prefix}pub use {source}::*")
    elif source.rsplit("::", 1)[-1] == name:
        lines.append(f"{scope_prefix}pub use {source}")
    else:
        lines.append(f"{scope_prefix}pub use {source} as {name}")


def walk_module(
    mod_id: str,
    path_prefix: str,
    crate_ident: str,
    index: dict[str, Any],
    visited: set[tuple[str, str]],
    lines: list[str],
) -> None:
    visit_key = (f"mod:{mod_id}", path_prefix)
    if visit_key in visited:
        return
    visited.add(visit_key)
    mod_item = index.get(mod_id)
    if not mod_item:
        return
    mod_data = (mod_item.get("inner") or {}).get("module")
    if not isinstance(mod_data, dict):
        return

    for child_id in mod_data.get("items", []):
        cid = str(child_id)
        child = index.get(cid)
        if not child:
            continue
        if child.get("crate_id") != 0:
            continue
        if child.get("visibility") != "public":
            continue
        if is_doc_hidden(child.get("attrs")):
            continue

        inner = child.get("inner") or {}
        if not isinstance(inner, dict) or not inner:
            continue

        if "use" in inner or "import" in inner:
            u = inner.get("use") or inner.get("import")
            expand_use(u, path_prefix, crate_ident, index, visited, lines)
            continue

        cname = child.get("name", "")
        item_path = f"{path_prefix}::{cname}"
        emit_item(cid, item_path, crate_ident, index, visited, lines)


def extract_crate_api(crate_pkg: str, crate_lib: str, target_dir: pathlib.Path) -> list[str]:
    env = os.environ.copy()
    env["RUSTC_BOOTSTRAP"] = "1"
    cmd = ["cargo", "rustdoc"]
    if (ROOT / "Cargo.lock").is_file():
        cmd.append("--locked")
    cmd.extend(
        [
            "--lib",
            "-p",
            crate_pkg,
            "--no-default-features",
            "--",
            "-Z",
            "unstable-options",
            "--output-format",
            "json",
        ]
    )
    proc = subprocess.run(cmd, cwd=ROOT, env=env, capture_output=True, text=True)
    if proc.returncode != 0:
        sys.stderr.write(
            f"FAIL: rustdoc JSON generation failed for {crate_pkg}:\n{proc.stderr}\n"
        )
        raise RuntimeError(f"rustdoc failed for {crate_pkg}")

    json_path = target_dir / "doc" / f"{crate_lib}.json"
    if not json_path.is_file():
        raise FileNotFoundError(f"expected rustdoc JSON not found: {json_path}")

    data = json.loads(json_path.read_text(encoding="utf-8"))
    index = data.get("index") or {}
    root_id = str(data["root"])
    root_item = index.get(root_id)
    if not root_item:
        raise RuntimeError(f"missing root item {root_id} in {json_path}")
    crate_ident = root_item.get("name") or crate_lib

    lines: list[str] = []
    walk_module(root_id, crate_ident, crate_ident, index, set(), lines)
    return sorted(set(lines))


def summarize_items(items: list[str]) -> str:
    counts = {
        "mod": 0,
        "struct": 0,
        "enum": 0,
        "field": 0,
        "variant": 0,
        "fn": 0,
        "trait": 0,
        "type": 0,
        "const": 0,
        "static": 0,
        "reexport": 0,
    }
    for line in items:
        s = line
        if s.startswith("#[non_exhaustive] "):
            s = s[len("#[non_exhaustive] ") :]
        if s.startswith("pub mod "):
            counts["mod"] += 1
        elif s.startswith("pub struct "):
            counts["struct"] += 1
        elif s.startswith("pub enum "):
            counts["enum"] += 1
        elif s.startswith("pub field "):
            counts["field"] += 1
        elif s.startswith("pub variant "):
            counts["variant"] += 1
        elif s.startswith("pub trait ") or s.startswith("pub unsafe trait ") or s.startswith("pub auto trait "):
            counts["trait"] += 1
        elif s.startswith("pub type "):
            counts["type"] += 1
        elif s.startswith("pub const "):
            counts["const"] += 1
        elif s.startswith("pub static "):
            counts["static"] += 1
        elif " fn " in s or s.startswith("pub fn "):
            counts["fn"] += 1
        elif "pub use " in s:
            counts["reexport"] += 1
    return " ".join(f"{k}={v}" for k, v in counts.items())


def generate_snapshot() -> str:
    target_dir, crates = load_publishable_lib_crates()
    per_crate: list[tuple[str, list[str]]] = []
    all_items: list[str] = []
    total_items = 0
    for pkg_name, lib_name in crates:
        items = extract_crate_api(pkg_name, lib_name, target_dir)
        per_crate.append((pkg_name, items))
        all_items.extend(items)
        total_items += len(items)

    counts = ", ".join(f"{name}={len(items)}" for name, items in per_crate)
    out: list[str] = [
        "# hwp2x Public API Snapshot (full recursive re-export & glob expansion)",
        "# Generated by scripts/public_api_snapshot.py -- do not edit manually.",
        f"# Summary: crates={len(per_crate)} total_items={total_items}",
        f"# Breakdown: {summarize_items(all_items)}",
        f"# Crates: {counts}",
        "",
    ]
    for pkg_name, items in per_crate:
        out.append(f"## crate {pkg_name} ({len(items)} items)")
        out.extend(items)
        out.append("")
    return "\n".join(out)


def main() -> int:
    parser = argparse.ArgumentParser(
        description="Generate or verify deterministic hwp2x public API snapshot."
    )
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument(
        "--update",
        action="store_true",
        help="Regenerate docs/api/public-api.snapshot.txt",
    )
    mode.add_argument(
        "--check",
        action="store_true",
        help="Verify docs/api/public-api.snapshot.txt matches current API",
    )
    mode.add_argument(
        "--dry-run",
        action="store_true",
        help="Generate snapshot in memory and print summary without writing to disk",
    )
    args = parser.parse_args()

    rendered = generate_snapshot()
    summary_lines = [
        line
        for line in rendered.splitlines()
        if line.startswith("# Summary:")
        or line.startswith("# Breakdown:")
        or line.startswith("# Crates:")
    ]

    if args.dry_run:
        print("DRY_RUN: generated public API snapshot in memory")
        for line in summary_lines:
            print(line)
        return 0

    if args.update:
        SNAPSHOT_PATH.parent.mkdir(parents=True, exist_ok=True)
        SNAPSHOT_PATH.write_text(rendered, encoding="utf-8")
        print(f"UPDATED: {SNAPSHOT_PATH.relative_to(ROOT)}")
        for line in summary_lines:
            print(line)
        return 0

    if not SNAPSHOT_PATH.is_file():
        sys.stderr.write(
            f"FAIL: missing snapshot file {SNAPSHOT_PATH.relative_to(ROOT)}.\n"
            "Run: python3 scripts/public_api_snapshot.py --update\n"
        )
        return 1

    existing = SNAPSHOT_PATH.read_text(encoding="utf-8")
    if existing == rendered:
        print(f"OK: {SNAPSHOT_PATH.relative_to(ROOT)} matches current public API")
        for line in summary_lines:
            print(line)
        return 0

    diff = difflib.unified_diff(
        existing.splitlines(keepends=True),
        rendered.splitlines(keepends=True),
        fromfile=str(SNAPSHOT_PATH.relative_to(ROOT)),
        tofile="generated-public-api.snapshot.txt",
    )
    sys.stderr.write("FAIL: public API snapshot drift detected:\n")
    sys.stderr.writelines(diff)
    sys.stderr.write(
        "\nIf this API change is intentional, run:\n"
        "  python3 scripts/public_api_snapshot.py --update\n"
    )
    return 1


if __name__ == "__main__":
    sys.exit(main())
