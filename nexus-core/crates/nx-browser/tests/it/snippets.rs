//! What Core sends to browser-use and to the model is what Python makes (`fixtures/generate.py`).

use nx_browser::ext::comment_message;
use nx_browser::snippets;
use serde_json::{Value, json};

#[test]
fn snippets_and_comments_are_what_python_makes() {
    let python: Value = serde_json::from_str(include_str!("../fixtures/python.json")).unwrap();
    let config = snippets::phone_config("s'1", "np\"x", "", "nx\\1é\n");
    let made = [
        ("guard", snippets::guard(&["a".into(), "b'c".into()], true, false, "Google Chrome")),
        ("guard_empty", snippets::guard(&[], false, true, "")),
        ("close_tabs", snippets::close_tabs(&["T1".into(), "T'2".into()])),
        ("front_tab", snippets::front_tab("T1")),
        ("shot_tab", snippets::shot_tab("T1")),
        ("stop_phone", snippets::stop_phone_daemon("npx")),
        ("phone_config", config),
        ("reset_emulation", snippets::reset_emulation("T1")),
        ("overlay", snippets::overlay(true)),
    ];
    for (name, text) in made {
        assert_eq!(text, python[name].as_str().unwrap(), "{name}");
    }
    let comment = &python["comment"];
    let (target, parts, images) = comment_message(&comment["body"], comment["owner"].as_str()).unwrap();
    assert_eq!(target, comment["target"].as_str().unwrap());
    assert_eq!(Value::from(images), comment["images"]);
    let expected = comment["parts"].as_array().unwrap();
    assert_eq!(parts.len(), expected.len());
    for (part, want) in parts.iter().zip(expected) {
        assert_eq!(part.text, want["text"].as_str().unwrap());
        assert_eq!(part.label.as_deref(), want["label"].as_str());
        assert_eq!(part.collapsed, want["collapsed"] == true);
    }
    assert!(comment_message(&json!({"target": "T", "pins": [{"x": 1, "y": 1, "w": 1, "h": 1}]}), None).is_err());
}
