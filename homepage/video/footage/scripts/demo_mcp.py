#!/usr/bin/env python3
"""A tiny real MCP server over stdio (JSON-RPC 2.0, newline-delimited): an in-memory orders database.

Tools: orders_lookup(order_id), orders_by_status(status), inventory_count(sku). Used by the MCP scene; nothing here
touches the network.
"""
import json
import sys

ORDERS = {
    "A-1042": {"customer": "Mira Okafor", "status": "shipped", "total": 128.40, "items": ["desk lamp", "usb hub"]},
    "A-1043": {"customer": "Jon Ito", "status": "pending", "total": 54.00, "items": ["notebook x3"]},
    "A-1044": {"customer": "Lena Voss", "status": "pending", "total": 310.99, "items": ["monitor arm", "webcam"]},
}
STOCK = {"lamp-01": 14, "hub-07": 0, "arm-22": 6}
TOOLS = [
    {"name": "orders_lookup", "description": "Look up one order by id.",
     "inputSchema": {"type": "object", "properties": {"order_id": {"type": "string"}}, "required": ["order_id"]}},
    {"name": "orders_by_status", "description": "List order ids with a given status (pending, shipped).",
     "inputSchema": {"type": "object", "properties": {"status": {"type": "string"}}, "required": ["status"]}},
    {"name": "inventory_count", "description": "Units in stock for a SKU.",
     "inputSchema": {"type": "object", "properties": {"sku": {"type": "string"}}, "required": ["sku"]}},
]


def call(name, args):
    if name == "orders_lookup":
        return json.dumps(ORDERS.get(args.get("order_id"), {"error": "no such order"}), indent=1)
    if name == "orders_by_status":
        return json.dumps([k for k, v in ORDERS.items() if v["status"] == args.get("status")])
    if name == "inventory_count":
        return json.dumps({"sku": args.get("sku"), "in_stock": STOCK.get(args.get("sku"), 0)})
    raise KeyError(name)


def reply(id_, result=None, error=None):
    msg = {"jsonrpc": "2.0", "id": id_, **({"error": error} if error else {"result": result})}
    sys.stdout.write(json.dumps(msg) + "\n")
    sys.stdout.flush()


for line in sys.stdin:
    if not line.strip():
        continue
    req = json.loads(line)
    method, id_ = req.get("method"), req.get("id")
    if id_ is None:
        continue  # notifications (initialized ...)
    if method == "initialize":
        import time
        time.sleep(1.5)  # a visible "connecting" state
        reply(id_, {"protocolVersion": req["params"].get("protocolVersion", "2025-03-26"),
                    "capabilities": {"tools": {}}, "serverInfo": {"name": "shop-db", "version": "1.0.0"}})
    elif method == "tools/list":
        reply(id_, {"tools": TOOLS})
    elif method == "tools/call":
        p = req["params"]
        try:
            reply(id_, {"content": [{"type": "text", "text": call(p["name"], p.get("arguments") or {})}], "isError": False})
        except KeyError:
            reply(id_, error={"code": -32602, "message": "unknown tool"})
    elif method in ("ping",):
        reply(id_, {})
    else:
        reply(id_, error={"code": -32601, "message": "method not found"})
