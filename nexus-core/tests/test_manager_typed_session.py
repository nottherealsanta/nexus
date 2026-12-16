from manager_support import Harness, until


async def test_typed_prompt_runs_in_selected_manager_session_without_call(tmp_path, monkeypatch):
    h = Harness(tmp_path, monkeypatch)
    try:
        older = h.manager._new_episode("mock/manager_demo")
        newer = h.manager._new_episode("mock/manager_demo")
        response = await h.client.post(f"/api/session/{older.id}/prompt", json={"text": "what is going on?"})
        assert response.status_code == 202, response.text
        await until(lambda: h.manager.call is None)
        messages = h.store.messages(older.id)
        assert any("what is going on?" in str(message.message.parts) for message in messages)
        assert h.store.turns_for_session(older.id)[-1]["status"] == "completed"
        assert not h.store.turns_for_session(newer.id)
    finally:
        await h.close()
