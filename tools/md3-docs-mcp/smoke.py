import json, os, subprocess
from pathlib import Path

entry = Path(__file__).parent / "node_modules/md3-docs-mcp/dist/index.js"
proxy = "http://127.0.0.1:2080"
env = dict(os.environ, HTTP_PROXY=proxy, HTTPS_PROXY=proxy, ALL_PROXY=proxy,
           NO_PROXY="", NODE_USE_ENV_PROXY="1", MD3_WARMUP="0")
env.pop("LD_PRELOAD", None)
with subprocess.Popen(["/usr/bin/node", str(entry)], env=env, text=True,
                      stdin=subprocess.PIPE, stdout=subprocess.PIPE) as p:
    def send(method, params, id=None):
        msg = dict(jsonrpc="2.0", method=method, params=params)
        if id is not None:
            msg["id"] = id
        p.stdin.write(json.dumps(msg) + "\n")
        p.stdin.flush()
        if id is not None:
            result = json.loads(p.stdout.readline())
            assert result["id"] == id and "result" in result, result
            return result["result"]
    hello = send("initialize", dict(protocolVersion="2025-11-25", capabilities={},
                 clientInfo=dict(name="local-smoke", version="1")), 1)
    print(hello["serverInfo"], flush=True)
    send("notifications/initialized", {})
    tools = send("tools/list", {}, 2)["tools"]
    print([t["name"] for t in tools], flush=True)
    tool = next(t for t in tools if t["name"] == "read_md3_doc")
    print(tool["inputSchema"], flush=True)
    result = send("tools/call", dict(name=tool["name"],
                  arguments=dict(path="components/buttons/guidelines")), 3)
    text = json.dumps(result, ensure_ascii=False)
    assert not result.get("isError") and "https://m3.material.io/" in text and len(text) > 1000, text
    print("Official guideline read:", len(text), "characters")
    p.stdin.close()
