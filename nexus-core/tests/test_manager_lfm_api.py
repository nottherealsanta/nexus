import asyncio
import json
import socket

import pytest
import uvicorn
import websockets
from aiohttp import web
from manager_support import TOKEN, Harness, until


@pytest.mark.asyncio
async def test_lfm_proxy_and_turn_check(tmp_path, monkeypatch):
    received = []
    busy = False

    async def voice(request):
        ws = web.WebSocketResponse()
        await ws.prepare(request)
        await ws.send_json({"type": "ready", "rate": 24000, "trelis": True})
        async for message in ws:
            if message.type == web.WSMsgType.BINARY:
                received.append(message.data)
                await ws.send_bytes(b"output")
                await ws.send_json({"type": "delegate", "turn": 7, "heard": "What is the weather?"})
                await ws.send_json({"type": "tool", "turn": 7, "name": "ask_manager", "text": "Asking"})
            elif message.type == web.WSMsgType.TEXT:
                received.append(json.loads(message.data))
                if received[-1].get("type") == "speak":
                    await ws.send_json({"type": "done", "turn": 7, "text": received[-1]["text"]})
        return ws

    checked = []

    async def check(request):
        checked.append(dict(request.query))
        assert await request.read() == b"samples"
        assert request.headers["Origin"].startswith("http://127.0.0.1:")
        return web.json_response({"busy": True} if busy else {"finished": True}, status=503 if busy else 200)

    fake = web.Application()
    fake.router.add_get('/voice', voice)
    fake.router.add_post('/turn-check', check)
    runner = web.AppRunner(fake)
    await runner.setup()
    site = web.TCPSite(runner, '127.0.0.1', 0)
    await site.start()
    port = site._server.sockets[0].getsockname()[1]
    h = Harness(tmp_path, monkeypatch, mode="lfm")
    supervisor = h.app.state.lfm
    supervisor.port = port
    supervisor.state = "ready"

    starts = []

    async def start():
        starts.append(True)

    monkeypatch.setattr(supervisor, "start", start)
    heard = []

    def utterance(call, text, id):
        heard.append((call, text, id))
        h.manager.live.speak("It is sunny.", id)
        h.manager.live.turn_done(id, True, None)

    monkeypatch.setattr(h.manager, "live_utterance", utterance)
    h.open_stream()
    result = await h.start()
    assert result["mode"] == "lfm" and h.manager.call.call_id == result["call_id"]
    sid = h.stream.stream_id
    await until(lambda: starts)
    status = await h.client.get('/api/manager/lfm')
    assert status.json()['state'] == 'ready'
    response = await h.client.post('/api/manager/lfm/turn-check',
                                    params={'stream_id': sid, 'trailing_ms': 1200}, content=b'samples')
    assert response.status_code == 200 and response.json() == {"finished": True}
    assert checked[-1]["trailing_ms"] == "1200" and "stream_id" in checked[-1]
    busy = True
    response = await h.client.post('/api/manager/lfm/turn-check', params={'stream_id': sid}, content=b'samples')
    assert response.status_code == 503 and response.json() == {"busy": True}
    assert (await h.client.post('/api/manager/lfm/turn-check', content=b'samples')).status_code == 403

    sock = socket.socket()
    sock.bind(('127.0.0.1', 0))
    sock.listen()
    core_port = sock.getsockname()[1]
    server = uvicorn.Server(uvicorn.Config(h.app, lifespan='off', log_level='error'))
    task = asyncio.create_task(server.serve(sockets=[sock]))
    await until(lambda: server.started)
    try:
        with pytest.raises(websockets.InvalidStatus):
            async with websockets.connect(f'ws://127.0.0.1:{core_port}/api/manager/lfm/voice?stream_id={sid}'):
                pass
        with pytest.raises(websockets.InvalidStatus):
            async with websockets.connect(f'ws://127.0.0.1:{core_port}/api/manager/lfm/voice?token={TOKEN}&stream_id=other'):
                pass
        async with websockets.connect(f'ws://127.0.0.1:{core_port}/api/manager/lfm/voice?token={TOKEN}&stream_id={sid}') as ws:
            assert json.loads(await ws.recv())['type'] == 'ready'
            await ws.send(b'input')
            assert await ws.recv() == b'output'
            assert json.loads(await ws.recv())['type'] == 'tool'
            assert json.loads(await ws.recv()) == {"type": "done", "turn": 7, "text": "It is sunny."}
        assert heard == [(h.manager.call, 'What is the weather?', '7')]
        assert received[0]['type'] == 'status' and received[1:] == [b'input', {"type": "speak", "turn": 7, "text": "It is sunny."}]
    finally:
        server.should_exit = True
        await task
        await h.close()
        await runner.cleanup()
