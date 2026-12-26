//! Differential checks against Python for the exact MCP tool definitions and `difflib.SequenceMatcher.ratio()`.

#[test]
fn mcp_definitions_and_sequence_matcher_equal_python() {
    if crate::skip() {
        return;
    }
    let expected = crate::python("parity.py", &[]);
    let listing = "server alpha:\n  alpha/read  Read a file\n\nserver beta:\n  beta/write  Write a file (x)";
    assert_eq!(
        serde_json::to_value(nx_manager::tools::mcp_definitions(listing)).unwrap(),
        expected["mcp"],
    );
    let samples = expected["ratio_samples"].as_array().unwrap();
    let ratios = expected["ratios"].as_array().unwrap();
    for (i, (sample, expected)) in samples.iter().zip(ratios).enumerate() {
        let a = sample[0].as_str().unwrap();
        let b = sample[1].as_str().unwrap();
        let got = nx_manager::tools::sequence_ratio(a, b);
        let want = expected.as_f64().unwrap();
        assert!((got - want).abs() < 1e-12, "sample {i}: {a:?} vs {b:?}: got {got}, want {want}");
    }
    let names: Vec<String> = nx_manager::tools::ManagerTools::specs(true).into_iter().map(|s| s.name).collect();
    assert!(names.iter().any(|n| n == "mcp_tool_search") && names.iter().any(|n| n == "mcp_call"));
    let base: Vec<String> = nx_manager::tools::ManagerTools::specs(false).into_iter().map(|s| s.name).collect();
    assert!(!base.iter().any(|n| n == "mcp_tool_search") && !base.iter().any(|n| n == "mcp_call"));
}
