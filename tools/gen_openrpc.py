#!/usr/bin/env python3
"""Writes docs/rpc.json (OpenRPC 1.3) from the RPC trait in crates/dex-rpc/src/api.rs and the result structs in
crates/dex-node/src. Run from the repository root:  python3 tools/gen_openrpc.py
A test (crates/dex-rpc/tests/openrpc.rs) checks that the methods in the file are exactly the ones the server
registers, so a new method without a regenerated document fails the build."""
import json, re, glob

API = open("crates/dex-rpc/src/api.rs").read()
ERR = open("crates/dex-types/src/error.rs").read()
VERSION = re.search(r'^version\s*=\s*"([^"]+)"', open("Cargo.toml").read(), re.M)
VERSION = VERSION.group(1) if VERSION else "0"

# ---------- structs ----------
structs = {}
for path in glob.glob("crates/dex-node/src/**/*.rs", recursive=True):
    text = open(path).read()
    for m in re.finditer(r"((?:[ \t]*///[^\n]*\n)*)[ \t]*#\[derive\([^\)]*Serialize[^\)]*\)\]\n(?:[ \t]*#\[[^\n]*\]\n)*pub struct (\w+) \{\n(.*?)\n\}", text, re.S):
        doc, name, body = m.groups()
        fields = []
        pending = []
        for line in body.split("\n"):
            line = line.strip()
            if line.startswith("///"):
                pending.append(line[3:].strip())
            else:
                f = re.match(r"pub (\w+): (.+),$", line)
                if f:
                    fields.append((f.group(1), f.group(2).strip(), " ".join(pending)))
                pending = []
        structs[name] = (" ".join(l.strip()[3:].strip() for l in doc.strip().split("\n") if l.strip()), fields)

def schema(ty):
    ty = re.sub(r"\b(?:crate|dex_node|super)::", "", ty.strip())
    prim = {"String": "string", "bool": "boolean", "f32": "number", "f64": "number"}
    for i in ("u8", "u16", "u32", "u64", "usize", "i32", "i64"):
        prim[i] = "integer"
    if ty in prim:
        return {"type": prim[ty]}
    m = re.fullmatch(r"Option<(.+)>", ty)
    if m:
        return {"anyOf": [schema(m.group(1)), {"type": "null"}]}
    m = re.fullmatch(r"Vec<(.+)>", ty)
    if m:
        return {"type": "array", "items": schema(m.group(1))}
    if ty in ("serde_json::Value", "Value"):
        return {}
    if ty == "()":
        return {"type": "null"}
    if ty in structs:
        return {"$ref": f"#/components/schemas/{ty}"}
    raise SystemExit(f"unknown type in the API: {ty}")

components = {}
def need(ty):
    for name in re.findall(r"\b[A-Z]\w+\b", ty):
        if name in structs and name not in components:
            doc, fields = structs[name]
            for _, t, _ in fields:
                need(t)
            props = {}
            for fname, t, fdoc in fields:
                s = schema(t)
                if fdoc:
                    s = {**s, "description": fdoc}
                props[fname] = s
            components[name] = {"type": "object", "description": doc, "properties": props, "required": [f for f, t, _ in fields if not t.startswith("Option<")]}

# ---------- methods ----------
methods = []
for trait in re.finditer(r'#\[rpc\(server, namespace = "(\w+)"[^\]]*\]\npub trait \w+ \{(.*?)\n\}', API, re.S):
    ns, body = trait.groups()
    for m in re.finditer(r"((?:[ \t]*///[^\n]*\n)+)[ \t]*#\[(method|subscription)\(([^\]]*)\)\]\n\s*async fn (\w+)\(&self(.*?)\) -> ([^;]+);", body, re.S):
        doc, kind, attrs, fn, params, ret = m.groups()
        desc = " ".join(l.strip()[3:].strip() for l in doc.strip().split("\n"))
        name = re.search(r'name = "(\w+)"', attrs).group(1)
        plist = []
        for p in re.findall(r",\s*(\w+):\s*([^,]+(?:<[^>]*>)?)", params):
            plist.append(p)
        ps = []
        for pname, pty in plist:
            need(pty)
            ps.append({"name": pname, "required": not pty.strip().startswith("Option<"), "schema": schema(pty)})
        entry = {"name": f"{ns}.{name}", "summary": desc.split(". ")[0].rstrip(".") + ".", "description": desc, "paramStructure": "either", "params": ps}
        if kind == "method":
            rt = re.fullmatch(r"RpcResult<(.+)>", ret.strip()).group(1)
            need(rt)
            entry["result"] = {"name": "result", "schema": schema(rt)}
        else:
            item = re.search(r"item = (\w+)", attrs).group(1)
            unsub = re.search(r'unsubscribe = "(\w+)"', attrs).group(1)
            notif = re.search(r'=> "(\w+)"', attrs).group(1)
            need(item)
            entry["result"] = {"name": "subscription id", "schema": {"type": "string"}}
            entry["x-subscription"] = {"notification": f"{ns}.{notif}", "unsubscribe": f"{ns}.{unsub}", "item": schema(item)}
            methods.append(entry)
            methods.append({"name": f"{ns}.{unsub}", "summary": "Ends a subscription.", "description": f"Ends the subscription made with {ns}.{name}.", "paramStructure": "by-position", "params": [{"name": "subscription id", "required": True, "schema": {"type": "string"}}], "result": {"name": "result", "schema": {"type": "boolean"}}})
            continue
        methods.append(entry)

# registered by hand in dex-rpc/src/lib.rs
methods.append({"name": "node.methods", "summary": "Every method this dexd serves.", "description": "Every method this dexd serves, sorted by name.", "paramStructure": "either", "params": [], "result": {"name": "result", "schema": {"type": "array", "items": {"type": "string"}}}})
methods.sort(key=lambda m: m["name"])

# ---------- error codes ----------
errors = {}
codes = dict((n, int(v)) for n, v in re.findall(r"^\s+(\w+) = (\d+),", ERR, re.M))
for n, hint in re.findall(r'ErrorCode::(\w+) =>\s*(?:\{\s*)?"((?:[^"\\]|\\.)*)"', ERR):
    if n in codes:
        errors[n] = {"code": codes[n], "message": n, "data": {"hint": hint}}

doc = {
    "openrpc": "1.3.2",
    "info": {
        "title": "dexd JSON-RPC",
        "version": VERSION,
        "description": "dexd's local API. Send JSON-RPC 2.0 over HTTP or WebSocket to the RPC address (default 127.0.0.1:7650) with 'Authorization: Bearer <contents of rpc.cookie>'. Browsers cannot set headers on a WebSocket: a page served by dexd itself may send the token as the WebSocket protocol 'dex.token.<token>' instead. Errors carry a stable numeric code, a plain-English message and data.hint (see components.errors). Generated by tools/gen_openrpc.py; the prose is in docs/rpc.md.",
    },
    "servers": [{"name": "local dexd", "url": "http://127.0.0.1:7650"}],
    "methods": methods,
    "components": {"schemas": dict(sorted(components.items())), "errors": dict(sorted(errors.items(), key=lambda kv: kv[1]["code"]))},
}
open("docs/rpc.json", "w").write(json.dumps(doc, indent=2) + "\n")
print(f"{len(methods)} methods, {len(components)} schemas, {len(errors)} error codes")
