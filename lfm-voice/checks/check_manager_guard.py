from lfm_voice.manager_tools import matches_manager_request


call = {"function": {"name": "ask_manager", "arguments": {"request": "weather"}}}
assert not matches_manager_request(call, "hmm um mm-hmm okay")
assert not matches_manager_request(call, "well weather")
assert matches_manager_request(call, "um current weather")
assert not matches_manager_request({"function": {"name": "other", "arguments": {}}}, "current weather")
print("manager guard checks passed")
