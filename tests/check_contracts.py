"""Validate the HTTP fixtures emitted by rest_and_mcp_contracts against both APIs."""

import json
import sys

from jsonschema import Draft202012Validator as Validator


with open(sys.argv[1], encoding="utf-8") as stream:
    data = json.load(stream)

spec = data["spec"]
for schema in spec["components"]["schemas"].values():
    Validator.check_schema(schema)

tools = {tool["name"]: tool for tool in data["tools"]}
inputs = {}
for path in spec["paths"].values():
    if "post" not in path:
        continue
    post = path["post"]
    name = post["operationId"]
    for side, body in [("input", post["requestBody"]), ("output", post["responses"]["200"])]:
        mcp = tools[name][side + "Schema"]
        Validator.check_schema(mcp)
        ref = body["content"]["application/json"]["schema"]["$ref"]
        rest = spec["components"]["schemas"][ref.split("/")[-1]]
        assert set(mcp["properties"]) == set(rest["properties"]), name
        assert set(mcp.get("required", [])) == set(rest.get("required", [])), name
        validators = [Validator(mcp), Validator({"components": spec["components"], "$ref": ref})]
        for validator in validators:
            validator.validate(data["cases"][name][side])
        if side == "input":
            inputs[name] = validators


def check(name, valid, **changes):
    args = {**data["cases"][name]["input"], **changes}
    for validator in inputs[name]:
        assert validator.is_valid(args) == valid, (name, args)


check("search_symbols", True, limit=100)
check("search_symbols", False, limit=101)
check("search_symbols", False, limit=0)
check("search_symbols", False, query="  ")
check("search_symbols", False, repo_slug="a..b")
check("search_symbols", False, project_key="a" * 129)
check("read_code_batch", False, items=[])
check("read_code_batch", True, items=[{"path": "a"}] * 20)
check("read_code_batch", False, items=[{"path": "a"}] * 21)
check("read_code_batch", False, items=[{"path": "a", "start_line": 0}])
check("find_file_dependents", False, path=None, query=" ")
check("find_file_dependents", True, path=None, query="charge")
check("get_code_history", False, path=None, symbol_name="charge")
check("get_code_history", True, path=None, symbol_name=None)
check("add_pull_request_comment", False, path=None, line=1)
check("add_pull_request_comment", True, path=None, line=None)
assert tools["search_symbols"]["inputSchema"]["properties"]["limit"]["default"] == 30
print(f"Validated {len(inputs)} REST and MCP contracts")
