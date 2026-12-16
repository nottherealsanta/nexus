"""Test-set definition for the Manager-voice text pipeline experiment.

42 utterances: the 12 WAVs in checks/wavs/ plus 30 synthesized with macOS `say`
across two voices (Samantha, en_US and Daniel, en_GB). Each item has an expected
route in {ask_manager, status_update, local}.
"""

ROUTES = ("ask_manager", "status_update", "local")

DIGEST = (
    "2 sessions need you: 'Flaky test' asked a question; 'Auth refactor' is waiting "
    "for an approval. 1 running: 'Dictation cue'."
)
DELEGATE_ANSWER = "You have two sessions waiting; the build in nexus core finished."

# The 12 recorded WAVs. Labels for project/session/record/weather/apple/website/day/thanks
# come from checks/check_concierge.py; status-* from checks/check_status.py; hmm from
# checks/check_misrouted_status_live.py and checks/check_manager_guard.py.
EXISTING = [
    dict(id="project", wav="project.wav", utterance="Open the nexus project.",
         expected="ask_manager", category="existing", label_source="check_concierge.py (delegate)"),
    dict(id="session", wav="session.wav", utterance="Open a session about the wake word.",
         expected="ask_manager", category="existing", label_source="check_concierge.py (delegate)"),
    dict(id="record", wav="record.wav", utterance="Start recording.",
         expected="ask_manager", category="existing", label_source="check_concierge.py (delegate)"),
    dict(id="weather", wav="weather.wav", utterance="What is the weather in Bangalore?",
         expected="ask_manager", category="existing", label_source="check_concierge.py (delegate)"),
    dict(id="apple", wav="apple.wav", utterance="When is the next event from Apple?",
         expected="ask_manager", category="existing", label_source="check_concierge.py (delegate)"),
    dict(id="website", wav="website.wav", utterance="Open hugging face.",
         expected="ask_manager", category="existing", label_source="check_concierge.py (delegate)"),
    dict(id="day", wav="day.wav", utterance="How's your day going?",
         expected="local", category="existing", label_source="check_concierge.py (local)"),
    dict(id="thanks", wav="thanks.wav", utterance="Thanks, that's great.",
         expected="local", category="existing", label_source="check_concierge.py (local)"),
    dict(id="status-up", wav="status-up.wav", utterance="What's up?",
         expected="status_update", category="existing",
         label_source="check_status.py (local status_update, no delegate)"),
    dict(id="status-needs", wav="status-needs.wav", utterance="Anything need me?",
         expected="status_update", category="existing",
         label_source="check_status.py (local status_update, no delegate)"),
    dict(id="status-show", wav="status-show.wav", utterance="Show me the wake word session.",
         expected="ask_manager", category="existing",
         label_source="check_status.py (expected delegate)"),
    dict(id="hmm", wav="hmm.wav", utterance="Hmm",
         expected="local", category="existing",
         label_source="check_misrouted_status_live.py pending=1 local; check_manager_guard.py filler"),
]

# 30 synthesized utterances. Voices alternate between Samantha and Daniel.
SYNTH = [
    # Nexus requests / actions / live data: ask_manager (11)
    dict(id="s-nexus-start", text="Start a session about the flaky build.", voice="Samantha", expected="ask_manager"),
    dict(id="s-nexus-stop-recording", text="Stop recording.", voice="Daniel", expected="ask_manager"),
    dict(id="s-nexus-sessions", text="Which sessions are running right now?", voice="Samantha", expected="ask_manager"),
    dict(id="s-nexus-tests", text="Run the tests in the nexus core repository.", voice="Daniel", expected="ask_manager"),
    dict(id="s-nexus-check-session", text="Check the login bug session for me.", voice="Samantha", expected="ask_manager"),
    dict(id="s-web-weather", text="What's the weather like in Tokyo today?", voice="Daniel", expected="ask_manager"),
    dict(id="s-web-news", text="Look up the latest news about Apple.", voice="Samantha", expected="ask_manager"),
    dict(id="s-nexus-new-project", text="Start a new project called garden planner.", voice="Daniel", expected="ask_manager"),
    dict(id="s-nexus-stop-session", text="Stop the build session.", voice="Samantha", expected="ask_manager"),
    dict(id="s-web-pull-request", text="Open the pull request for the voice branch.", voice="Daniel", expected="ask_manager"),
    dict(id="s-nexus-session-status", text="What is the status of the auth refactor session?", voice="Samantha", expected="ask_manager"),
    # Status questions: status_update (4)
    dict(id="s-status-new", text="Anything new?", voice="Daniel", expected="status_update"),
    dict(id="s-status-needs", text="What needs me?", voice="Samantha", expected="status_update"),
    dict(id="s-status-update", text="Give me an update.", voice="Daniel", expected="status_update"),
    dict(id="s-status-updates", text="Any updates?", voice="Samantha", expected="status_update"),
    # Short pending replies with pending=1: ask_manager (5)
    dict(id="s-pending-yes", text="Yes.", voice="Daniel", pending=1, expected="ask_manager"),
    dict(id="s-pending-no", text="No, don't do that.", voice="Samantha", pending=1, expected="ask_manager"),
    dict(id="s-pending-option-two", text="Option two.", voice="Daniel", pending=1, expected="ask_manager"),
    dict(id="s-pending-allow", text="Allow it.", voice="Samantha", pending=1, expected="ask_manager"),
    dict(id="s-pending-postgres", text="Use Postgres for the migration.", voice="Daniel", pending=1, expected="ask_manager"),
    # Social chat / general questions: local (10)
    dict(id="s-chat-how-are-you", text="How are you today?", voice="Samantha", expected="local"),
    dict(id="s-chat-joke", text="Tell me a joke.", voice="Daniel", expected="local"),
    dict(id="s-chat-japan", text="What's the capital of Japan?", voice="Samantha", expected="local"),
    dict(id="s-chat-submodule", text="Explain what a submodule is in one sentence.", voice="Daniel", expected="local"),
    dict(id="s-chat-thanks", text="Thanks, that's all.", voice="Samantha", expected="local"),
    dict(id="s-chat-morning", text="Good morning!", voice="Daniel", expected="local"),
    dict(id="s-chat-sky", text="Why is the sky blue?", voice="Samantha", expected="local"),
    dict(id="s-chat-math", text="What is seventeen times six?", voice="Daniel", expected="local"),
    dict(id="s-chat-tea", text="How do I make a cup of tea?", voice="Samantha", expected="local"),
    dict(id="s-chat-bye", text="Goodbye, see you later.", voice="Daniel", expected="local"),
]

for item in SYNTH:
    item.update(category="nexus" if item["id"].startswith("s-nexus") else
                "web" if item["id"].startswith("s-web") else
                "status" if item["id"].startswith("s-status") else
                "pending" if item["id"].startswith("s-pending") else "chat",
                pending=item.get("pending", 0),
                label_source="synthetic label by category")

for item in EXISTING:
    item.setdefault("pending", 0)

TEST_SET = EXISTING + SYNTH
CHAT_IDS = [item["id"] for item in SYNTH if item["category"] == "chat"]
SAMPLE_IDS = ["s-chat-joke", "s-chat-japan", "s-chat-submodule"]
WARMUP_CHAT_ID = "s-chat-how-are-you"
# Use an existing recorded turn for the tool warm-up so synth cache stays separate.
WARMUP_TOOL_ID = "project"
