#!/usr/bin/env python3
"""Validate (`--check`) or derive an `odools.toml` from an `odoo.conf`.

The server now reads `addons_path` from the `odoo.conf` next to `odools.toml` by itself, and
adds `<odoo_path>/odoo/addons`. Generating `odools.toml` is therefore optional; the main use of
this script is `--check` in CI.

Usage:
    odoo_conf_to_odools.py path/to/odoo.conf --odoo-path /path/to/odoo [--check]

Writes `odools.toml` next to the `odoo.conf`. Keys follow
server/src/core/config/config_key_spec.rs: `odoo_path`, `addons_paths`, `python_path`.
Relative paths in `odoo.conf` are resolved against the folder of `odoo.conf` and written
as absolute, normalized paths. Paths that do not exist on disk are reported as warnings
and not written.

With `--check`, nothing is written. Exit code is 1 if `odools.toml` is missing next to
`odoo.conf` (the server ignores the conf without it) or if an `addons_path` entry of
`odoo.conf` does not exist on disk. With `--check --strict` it also fails if the `odools.toml`
addons paths differ from the ones derived from `odoo.conf`; `<odoo_path>/odoo/addons` is never
counted as an extra path.
"""
import argparse
import configparser
import os
import sys

try:
    import tomllib
except ImportError:  # Python < 3.11
    tomllib = None


def parse_addons_path(raw, conf_dir):
    """Split a comma-separated addons_path. Returns a de-duplicated absolute list, order kept."""
    result = []
    seen = set()
    for item in raw.split(","):
        item = item.strip()
        if not item:
            continue
        item = os.path.expanduser(item)
        if not os.path.isabs(item):
            item = os.path.join(conf_dir, item)
        item = os.path.normpath(item)
        if item not in seen:
            seen.add(item)
            result.append(item)
    return result


def read_conf(conf_path):
    parser = configparser.ConfigParser(interpolation=None)
    with open(conf_path, encoding="utf-8") as f:
        parser.read_file(f)
    if not parser.has_section("options"):
        raise ValueError("no [options] section in %s" % conf_path)
    return parser.get("options", "addons_path", fallback="")


def resolve_odoo_path(value, conf_dir):
    value = os.path.expanduser(value)
    if not os.path.isabs(value):
        value = os.path.join(conf_dir, value)
    return os.path.normpath(value)


def toml_str(value):
    return '"%s"' % value.replace("\\", "\\\\").replace('"', '\\"')


def render(name, odoo_path, addons, python_path):
    lines = ["[[config]]", "name = %s" % toml_str(name)]
    if odoo_path:
        lines.append("odoo_path = %s" % toml_str(odoo_path))
    lines.append("addons_paths = [")
    lines.extend("  %s," % toml_str(p) for p in addons)
    lines.append("]")
    lines.append("python_path = %s" % toml_str(python_path))
    return "\n".join(lines) + "\n"


def derive(conf_path, odoo_path, name, python_path):
    """Returns (toml_text, addons, warnings)."""
    conf_dir = os.path.dirname(os.path.abspath(conf_path))
    warnings = []
    addons = []
    for p in parse_addons_path(read_conf(conf_path), conf_dir):
        if os.path.isdir(p):
            addons.append(p)
        else:
            warnings.append("path not found on disk, skipped: %s" % p)
    odoo = None
    if odoo_path:
        odoo = resolve_odoo_path(odoo_path, conf_dir)
        if not os.path.isdir(odoo):
            warnings.append("odoo_path not found on disk, skipped: %s" % odoo)
            odoo = None
    return render(name, odoo, addons, python_path), addons, odoo, warnings


def check(toml_path, addons, odoo, warnings=(), strict=False):
    """Returns a list of problem messages (empty when fine)."""
    if not os.path.isfile(toml_path):
        return ["%s does not exist" % toml_path]
    diffs = [w for w in warnings if w.startswith("path not found")]
    if not strict:
        return diffs
    if tomllib is None:
        return ["--check needs Python 3.11+ (tomllib)"]
    with open(toml_path, "rb") as f:
        data = tomllib.load(f)
    entries = data.get("config", [])
    have = set()
    odoo_paths = set()
    for entry in entries:
        have.update(entry.get("addons_paths", []))
        if "odoo_path" in entry:
            odoo_paths.add(entry["odoo_path"])
    for p in addons:
        if p not in have:
            diffs.append("in odoo.conf but missing in odools.toml: %s" % p)
    core = os.path.join(odoo, "odoo", "addons") if odoo else None
    for p in sorted(have - set(addons) - {core}):
        diffs.append("in odools.toml but not in odoo.conf (or not on disk): %s" % p)
    if odoo and odoo not in odoo_paths:
        diffs.append("odoo_path %s not found in odools.toml" % odoo)
    return diffs


def main(argv=None):
    ap = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    ap.add_argument("odoo_conf", help="path to odoo.conf")
    ap.add_argument("--odoo-path", help="path to the Odoo source (odoo_path)")
    ap.add_argument("--python-path", default="python3", help="python_path (default: python3)")
    ap.add_argument("--name", default="Odoo", help="config name (default: Odoo)")
    ap.add_argument("--check", action="store_true", help="do not write; exit 1 on problems")
    ap.add_argument("--strict", action="store_true", help="with --check: also require odools.toml to mirror odoo.conf")
    args = ap.parse_args(argv)

    if not os.path.isfile(args.odoo_conf):
        print("error: %s not found" % args.odoo_conf, file=sys.stderr)
        return 2
    try:
        text, addons, odoo, warnings = derive(
            args.odoo_conf, args.odoo_path, args.name, args.python_path)
    except (ValueError, configparser.Error) as e:
        print("error: %s" % e, file=sys.stderr)
        return 2
    for w in warnings:
        print("warning: %s" % w, file=sys.stderr)

    toml_path = os.path.join(os.path.dirname(os.path.abspath(args.odoo_conf)), "odools.toml")
    if args.check:
        diffs = check(toml_path, addons, odoo, warnings, args.strict)
        for d in diffs:
            print(d, file=sys.stderr)
        return 1 if diffs else 0
    with open(toml_path, "w", encoding="utf-8") as f:
        f.write(text)
    print("wrote %s (%d addons paths)" % (toml_path, len(addons)))
    return 0


if __name__ == "__main__":
    sys.exit(main())
