#!/usr/bin/env python3
"""A small JSON Schema (2020-12) validator for the keywords our contracts use:
type, const, enum, required, properties, additionalProperties: false, items,
pattern, minimum, oneOf, anyOf, allOf, not, if/then/else, $ref (#/$defs/...).
Test tooling only (no third-party package on CI hosts).

    minischema.py <schema.json> <records.jsonl>   -> exit 0 when every line validates
"""
import json
from pathlib import Path
import re
import sys

TYPES = {"object": dict, "array": list, "string": str, "boolean": bool, "null": type(None)}


def is_type(value, name):
    if name == "integer":
        return isinstance(value, int) and not isinstance(value, bool)
    if name == "number":
        return isinstance(value, (int, float)) and not isinstance(value, bool)
    return isinstance(value, TYPES[name])


def errors(value, schema, root, path="$"):
    if "$ref" in schema:
        node = root
        for part in schema["$ref"].lstrip("#/").split("/"):
            node = node[part]
        return errors(value, node, root, path)
    out = []
    if "type" in schema:
        names = schema["type"] if isinstance(schema["type"], list) else [schema["type"]]
        if not any(is_type(value, n) for n in names):
            return [f"{path}: expected {names}, got {type(value).__name__}"]
    if "const" in schema and value != schema["const"]:
        out.append(f"{path}: expected {schema['const']!r}")
    if "enum" in schema and value not in schema["enum"]:
        out.append(f"{path}: {value!r} not in {schema['enum']}")
    if isinstance(value, str) and "pattern" in schema and not re.search(schema["pattern"], value):
        out.append(f"{path}: {value!r} does not match {schema['pattern']}")
    if is_type(value, "number") and "minimum" in schema and value < schema["minimum"]:
        out.append(f"{path}: {value} < {schema['minimum']}")
    if isinstance(value, dict):
        for key in schema.get("required", []):
            if key not in value:
                out.append(f"{path}: missing {key}")
        props = schema.get("properties", {})
        for key, sub in value.items():
            if key in props:
                out += errors(sub, props[key], root, f"{path}.{key}")
            elif schema.get("additionalProperties") is False:
                out.append(f"{path}: unexpected {key}")
    if isinstance(value, list) and "items" in schema:
        for i, item in enumerate(value):
            out += errors(item, schema["items"], root, f"{path}[{i}]")
    if "oneOf" in schema:
        if sum(not errors(value, s, root, path) for s in schema["oneOf"]) != 1:
            out.append(f"{path}: not exactly one of oneOf")
    if "anyOf" in schema and not any(not errors(value, s, root, path) for s in schema["anyOf"]):
        out.append(f"{path}: none of anyOf")
    for sub in schema.get("allOf", []):
        out += errors(value, sub, root, path)
    if "not" in schema and not errors(value, schema["not"], root, path):
        out.append(f"{path}: matches a forbidden schema")
    if "if" in schema:
        branch = "then" if not errors(value, schema["if"], root, path) else "else"
        if branch in schema:
            out += errors(value, schema[branch], root, path)
    return out


def load_schema(path):
    """Expand this contract's local refs; never fetch remote schema resources."""
    path = Path(path).resolve()
    def expand(node, root):
        if isinstance(node, list):
            return [expand(value, root) for value in node]
        if not isinstance(node, dict):
            return node
        if "$ref" in node:
            file, fragment = node["$ref"].split("#", 1)
            if file:
                if Path(file).name != file or not file.endswith(".json"):
                    raise ValueError("only sibling schema references are supported")
                root = json.loads((path.parent / file).read_text())
            target = root
            for part in fragment.lstrip("/").split("/") if fragment else []:
                target = target[part]
            return expand(target, root)
        return {key: expand(value, root) for key, value in node.items()}
    root = json.loads(path.read_text())
    return expand(root, root)


def main(schema_path, records_path):
    schema = load_schema(schema_path)
    bad = 0
    for n, line in enumerate(open(records_path), 1):
        problems = errors(json.loads(line), schema, schema)
        if problems:
            bad += 1
            print(f"line {n}: " + "; ".join(problems[:5]))
    return 1 if bad else 0


if __name__ == "__main__":
    sys.exit(main(*sys.argv[1:3]))
