"""Read host configuration and reconstruct the MCP entries written by an installation (Python 3.9+)."""

import json
import re


def toml_tokens(text):
    # Keep strings (including multiline ones) as single tokens. Their contents
    # cannot introduce a table, a key, or the end of an inline table.
    atom = re.compile(r"""[ \t\r]+|#[^\n]*|[A-Za-z0-9_-]+|.""", re.DOTALL)
    pos = 0
    while pos < len(text):
        start = pos
        quote = text[pos]
        if quote in ("'", '"'):
            multiline = text.startswith(quote * 3, pos)
            pos += 3 if multiline else 1
            while pos < len(text):
                if quote == '"' and text[pos] == "\\":
                    pos += 2
                elif text[pos] == quote:
                    end = pos + 1
                    while multiline and end < len(text) and text[end] == quote and end - pos < 5:
                        end += 1
                    closed = not multiline or end - pos >= 3
                    pos = end
                    if closed:
                        break
                else:
                    pos += 1
        else:
            pos = atom.match(text, pos).end()
            if quote in " \t\r#":
                continue
        yield text[start:pos]


def groups(tokens, separator):
    group = []
    depth = 0
    for token in tokens:
        if token == separator and depth == 0:
            if group:
                yield group
            group = []
        else:
            group.append(token)
            if token in ("[", "{"):
                depth += 1
            elif token in ("]", "}"):
                depth -= 1
    if group:
        yield group


def string_value(token):
    if token.startswith(('"""', "'''")):
        return None  # An unsupported command value must keep the named entry unread.
    if token.startswith("'") and token.endswith("'"):
        return token[1:-1]
    if token.startswith('"'):
        # TOML also allows 8-digit Unicode escapes in basic strings.
        def escape(match):
            seq = match[0]
            return json.dumps(chr(int(seq[2:], 16)))[1:-1] if seq.startswith("\\U") else seq

        try:
            return json.loads(re.sub(r"\\(?:U[0-9A-Fa-f]{8}|.)", escape, token))
        except (ValueError, OverflowError):
            return None
    return None


def key_path(tokens):
    if not tokens or len(tokens) % 2 == 0 or any(dot != "." for dot in tokens[1::2]):
        return []
    parts = []
    for token in tokens[::2]:
        key = token if re.fullmatch(r"[A-Za-z0-9_-]+", token) else string_value(token)
        if key is None:
            return []
        parts.append(key)
    return parts


def toml_entries(parent, field):
    if "=" not in field:
        return
    split = field.index("=")
    path = key_path(field[:split])
    if not path:
        return
    path = parent + path
    value = field[split + 1:]
    yield path, string_value(value[0]) if len(value) == 1 else None
    if value[:1] == ["{"] and value[-1:] == ["}"]:
        for item in groups(value[1:-1], ","):
            yield from toml_entries(path, item)


def toml_fields(text):
    table = []
    for row in groups(toml_tokens(text), "\n"):
        if row[0] == "[":
            brackets = 2 if row[:2] == ["[", "["] else 1
            table = key_path(row[brackets:-brackets])
            yield table, None
        else:
            yield from toml_entries(table, row)


def toml_commands(text, table, server=None):
    named = False
    read_named = False
    for keys, value in toml_fields(text):
        if keys[:len(table)] != table:
            continue
        path = keys[len(table):]
        is_named = server is not None and path[:1] == [server]
        named = named or is_named
        if server is None:
            if path[-1:] == ["command"] and value:
                yield value
        elif len(path) == 2 and path[1] == "command" and value:
            read_named = read_named or is_named
            yield value
    if named and not read_named:
        yield None

def mcp_entry(command, env):
    entry = {"type": "stdio", "command": command, "args": ["mcp"]}
    if env is not None:
        entry["env"] = env
    return entry


def mcp_block(table, server, install_id, command, env):
    lines = ["# cord-plg:mcp:begin install_id=" + install_id, "[" + table + "." + server + "]",
             "command = " + json.dumps(command), 'args = ["mcp"]']
    if env is not None:
        fields = ", ".join(k + " = " + json.dumps(v) for k, v in env.items())
        lines.append("env = { " + fields + " }")
    lines.append("# cord-plg:mcp:end")
    return "\n".join(lines) + "\n"


def without_recorded_block(text, table, record, state):
    if not record or not record.get("mcp_server") or not state.get("mcp_command"):
        return text
    server = record["mcp_server"]
    block = mcp_block(table, server, record.get("mcp_install_id", state["install_id"]),
                      state["mcp_command"], record.get("mcp_env"))
    # A marker is a comment in TOML: keys after the end marker can still
    # belong to this server until the next table begins.
    server_fields = [(keys, value) for keys, value in toml_fields(text) if keys[:2] == [table, server]]
    if server_fields != list(toml_fields(block)):
        return text
    # Match whole lines. A repeated block or another setting for this server
    # outside the block makes removal ambiguous.
    lines = text.splitlines(keepends=True)
    block_lines = block.splitlines(keepends=True)
    start = block_lines[0]
    for index, line in enumerate(lines):
        if line != start:
            continue
        count = len(block_lines)
        if "".join(lines[index:index + count]) == block:
            rest = "".join(lines[:index] + lines[index + count:])
            if not any(keys[:2] == [table, server] for keys, _ in toml_fields(rest)):
                return rest
    return text
