use super::*;

/// A price in dollars per million tokens.
fn flat(prices: &Prices, model: &str) -> Option<f64> {
    prices.usd_per_mtok(model, || panic!("{model} is not priced by prompt size"))
}

/// The key check takes every value JSON has; given another kind, such as bytes from a
/// non-JSON reader, it says what it expects.
#[test]
fn the_key_check_names_what_it_expects() {
    let bytes = de::value::BytesDeserializer::<de::value::Error>::new(b"x");
    let err = Reader(false)
        .deserialize(bytes)
        .err()
        .expect("bytes are refused");
    assert_eq!(
        err.to_string(),
        "invalid type: byte array, expected a JSON value"
    );
}

#[test]
fn only_listed_model_ids_have_a_price() {
    let p = Prices::bundled();
    assert_eq!(flat(&p, "claude-opus-5-6"), Some(4.0));
    assert_eq!(flat(&p, "claude-sonnet-5-6"), Some(2.0));
    assert_eq!(p.usd_per_mtok("gpt-6.3-astra", || Some(272_000)), Some(8.0));
    assert_eq!(flat(&p, "claude-opus-5-5"), Some(4.0));
    assert_eq!(flat(&p, "claude-opus-4-8"), Some(5.0));
    assert_eq!(flat(&p, "claude-opus-4-5-20251101"), Some(5.0));
    assert_eq!(flat(&p, "claude-haiku-4-5-20251001"), Some(1.0));
    // GPT-6 models are priced by prompt size; these prompts are in the short tier.
    assert_eq!(p.usd_per_mtok("gpt-6.1-sol", || Some(272_000)), Some(2.0));
    assert_eq!(p.usd_per_mtok("gpt-6-luna", || Some(1)), Some(0.1));
    // GPT-6.2's long-context price applies to the whole request above 272,000 tokens.
    assert_eq!(p.usd_per_mtok("gpt-6.2-astra", || Some(272_000)), Some(8.0));
    assert_eq!(
        p.usd_per_mtok("gpt-6.2-astra", || Some(272_001)),
        Some(16.0)
    );
    assert_eq!(p.usd_per_mtok("gpt-6.2-sol", || Some(272_000)), Some(2.0));
    assert_eq!(p.usd_per_mtok("gpt-6.2-sol", || Some(272_001)), Some(4.0));
    assert_eq!(p.usd_per_mtok("gpt-5.6-sol", || Some(272_000)), Some(5.0));
    assert_eq!(p.usd_per_mtok("gpt-5.6-sol", || Some(272_001)), Some(10.0));
    assert_eq!(flat(&p, "gpt-5.3-codex"), Some(1.75));
    // Gemini 3/4 and Grok 4 models verified from official provider pricing pages.
    assert_eq!(flat(&p, "gemini-4-carbon"), Some(4.0));
    assert_eq!(flat(&p, "gemini-4-neon"), Some(3.0));
    assert_eq!(flat(&p, "gemini-4-hydrogen"), Some(1.5));
    assert_eq!(flat(&p, "gemini-3.8-flash"), Some(0.75));
    assert_eq!(
        p.usd_per_mtok("gemini-3.1-pro-preview", || Some(200_000)),
        Some(2.0)
    );
    assert_eq!(
        p.usd_per_mtok("gemini-3.1-pro-preview", || Some(200_001)),
        Some(4.0)
    );
    assert_eq!(p.usd_per_mtok("grok-4.7", || Some(199_999)), Some(2.0));
    assert_eq!(p.usd_per_mtok("grok-4.7", || Some(200_001)), Some(4.0));
    assert_eq!(p.usd_per_mtok("grok-4.3", || Some(199_999)), Some(1.25));
    assert_eq!(p.usd_per_mtok("grok-4.3", || Some(200_001)), Some(2.5));
    for unpriced in [
        "claude-opus-4-5",
        "claude-opus-4-1-20250805",
        "gpt-6-pro",
        "<synthetic>",
        "claude-opus-5-5-x",
        "",
        "GPT-6.1-SOL",
    ] {
        assert_eq!(flat(&p, unpriced), None, "{unpriced}");
    }
}

#[test]
fn bundled_grok_reaches_the_long_price_at_the_threshold() {
    let bundled = Prices::bundled();
    let file = Prices::from_file(BUNDLED, "explicit").unwrap();
    for model in ["grok-4.3", "grok-4.5", "grok-4.6", "grok-4.7"] {
        let (input, output) = if model == "grok-4.3" {
            (1.25, 2.5)
        } else {
            (2.0, 6.0)
        };
        assert_eq!(bundled.usd_per_mtok(model, || None), None);
        for (tokens, multiple) in [(199_999, 1.0), (200_000, 2.0), (200_001, 2.0)] {
            assert_eq!(
                bundled.usd_per_mtok(model, || Some(tokens)),
                Some(input * multiple)
            );
            assert_eq!(
                bundled.output_usd_per_mtok(model, Some(tokens)),
                Some(output * multiple)
            );
        }
        // An explicit `above` field keeps the supplied file's exclusive rule.
        assert_eq!(file.usd_per_mtok(model, || Some(200_000)), Some(input));
        assert_eq!(file.output_usd_per_mtok(model, Some(200_000)), Some(output));
    }
    assert_ne!(file.fingerprint(), bundled.fingerprint());
}

#[test]
fn the_bundled_file_prices_every_listed_model() {
    let p = Prices::bundled();
    assert_eq!(p.models.len(), 49);
    let mut tiered: Vec<&str> = p
        .models
        .iter()
        .filter(|(_, price)| !price.above.is_empty())
        .map(|(id, _)| id.as_str())
        .collect();
    tiered.sort_unstable();
    assert_eq!(
        tiered,
        [
            "claude-haiku-5-5",
            "gemini-3.1-pro-preview",
            "gemini-3.1-pro-preview-customtools",
            "gpt-5.6-luna",
            "gpt-5.6-sol",
            "gpt-5.6-terra",
            "gpt-6-astra",
            "gpt-6-luna",
            "gpt-6-sol",
            "gpt-6.1-sol",
            "gpt-6.1-terra",
            "gpt-6.2-astra",
            "gpt-6.2-sol",
            "gpt-6.3-astra",
            "grok-4.20-0309-non-reasoning",
            "grok-4.20-0309-reasoning",
            "grok-4.20-multi-agent-0309",
            "grok-4.3",
            "grok-4.5",
            "grok-4.6",
            "grok-4.7",
        ]
    );
    // OpenAI's long context doubles each GPT-6, GPT-6.2 and GPT-5.6 input price.
    for (id, price) in p.models.iter().filter(|(id, _)| id.starts_with("gpt-")) {
        if id != "gpt-5.3-codex" {
            assert_eq!(
                price.above,
                [(272_000, 2.0 * price.usd_per_mtok.unwrap())],
                "{id}"
            );
        }
    }
    assert!(
        p.models
            .values()
            .all(|price| price.usd_per_mtok.is_some_and(|u| u > 0.0))
    );
    assert_eq!(p.note(), NOTE);
}

#[test]
fn haiku_5_5_is_priced_by_the_prompt_that_read_it() {
    let p = Prices::bundled();
    let haiku = |tokens| p.usd_per_mtok("claude-haiku-5-5", || tokens);
    assert_eq!(haiku(Some(0)), Some(0.10));
    assert_eq!(haiku(Some(100_000)), Some(0.10));
    assert_eq!(haiku(Some(100_001)), Some(0.50));
    assert_eq!(haiku(None), None);
}

#[test]
fn output_rates_follow_prompt_size_without_reusing_input_prices() {
    let p = Prices::bundled();
    assert_eq!(
        p.output_usd_per_mtok("claude-opus-5-6", Some(100)),
        Some(20.0)
    );
    assert_eq!(
        p.output_usd_per_mtok("claude-sonnet-5-6", Some(100)),
        Some(10.0)
    );
    assert_eq!(
        p.output_usd_per_mtok("gpt-6.3-astra", Some(272_000)),
        Some(40.0)
    );
    assert_eq!(
        p.output_usd_per_mtok("gpt-6.3-astra", Some(272_001)),
        Some(60.0)
    );
    assert_eq!(p.output_usd_per_mtok("gpt-6.3-astra", None), None);
    assert_eq!(p.output_usd_per_mtok("claude-opus-5-6", None), Some(20.0));
    assert_eq!(p.output_usd_per_mtok("gemini-4-argon", Some(500)), None);
    let p = Prices::from_file(
        r#"{
        "x": {"input_cost_per_token": 1e-6, "output_cost_per_token": 2e-6,
              "output_cost_per_token_above_5k_tokens": 5e-6,
              "output_cost_per_token_above_2k_tokens": 3e-6},
        "y": {"input_cost_per_token": 1e-6},
        "z": {"output_cost_per_token": 1e-6, "effective_schedules": [
            {"effective_from":"2026-01-01T00:00:00Z","input_cost_per_token":1e-6}
        ]}
    }"#,
        "rates",
    )
    .unwrap();
    assert_eq!(p.output_usd_per_mtok("x", Some(2_000)), Some(2.0));
    assert_eq!(p.output_usd_per_mtok("x", Some(2_001)), Some(3.0));
    assert_eq!(p.output_usd_per_mtok("x", Some(5_001)), Some(5.0));
    for model in ["y", "z", "claude-opus-5-6"] {
        assert_eq!(p.output_usd_per_mtok(model, Some(1)), None);
    }
}

#[test]
fn a_price_file_replaces_the_bundled_prices() {
    let p = Prices::from_file(
        r#"{"sample_spec": {"input_cost_per_token": 0.0, "mode": "chat"},
            "new-model": {"input_cost_per_token": 3e-6, "output_cost_per_token": 1e-5,
                          "input_cost_per_token_batches": 1e-6},
            "image-model": {"output_cost_per_image": 0.04},
            "tiered": {"input_cost_per_token": 1e-6,
                       "input_cost_per_token_above_200k_tokens": 2e-6,
                       "input_cost_per_token_above_32k_tokens": 1.5e-6,
                       "input_cost_per_token_above_200k_tokens_batches": 9.0}}"#,
        "~/prices.json",
    )
    .expect("prices");
    assert_eq!(flat(&p, "new-model"), Some(3.0));
    assert_eq!(flat(&p, "sample_spec"), Some(0.0));
    assert_eq!(flat(&p, "image-model"), None);
    assert_eq!(flat(&p, "claude-opus-5-5"), None);
    let tiered = |tokens| p.usd_per_mtok("tiered", || Some(tokens));
    assert_eq!(tiered(32_000), Some(1.0));
    assert_eq!(tiered(32_001), Some(1.5));
    assert_eq!(tiered(200_000), Some(1.5));
    assert_eq!(tiered(200_001), Some(2.0));
    let note = p.note();
    assert!(note.contains("price file ~/prices.json"), "{note}");
    assert!(!note.contains("bundled"), "{note}");
}

/// Malformed price files and the error each must give.
const MALFORMED: [(&str, &str); 26] = [
    (
        "{\"m\": {\"input_cost_per_token\": 1e-6, \"x\": {\"a\": 1, \"a\": 2}}}",
        "price file ~/p.json: m: a appears twice in one object",
    ),
    (
        "{\"m\": {\"modes\": [0, {\"b\": 1, \"b\": {\"c\": 1, \"c\": 2}}], \"input_cost_per_token\": 1e-6}}",
        "m: b appears twice in one object",
    ),
    ("", "not valid JSON"),
    ("{\"m\": {\"input_cost_per_token\": 1e-6}", "not valid JSON"),
    (
        "{\"m\": {\"input_cost_per_token\": 1e-6, \"max_tokens\": 1e400}}",
        "not valid JSON: number out of range at line 1",
    ),
    (
        "{\"m\": {\"input_cost_per_token\": 1e400}}",
        "m: input_cost_per_token: not a number of at least 0",
    ),
    ("[]", "not a JSON object of model ids"),
    ("{\"m\": 1e-6}", "m: not a JSON object"),
    (
        "{\"m\": {\"input_cost_per_token\": \"1e-6\"}}",
        "m: input_cost_per_token: not a number of at least 0",
    ),
    (
        "{\"m\": {\"input_cost_per_token\": -1e-6}}",
        "m: input_cost_per_token: not a number of at least 0",
    ),
    (
        "{\"m\": {\"input_cost_per_token\": null}}",
        "m: input_cost_per_token: not a number of at least 0",
    ),
    (
        "{\"m\": {\"input_cost_per_token\": 1e303}}",
        "m: input_cost_per_token: not a number of at least 0",
    ),
    (
        "{\"m\": {\"input_cost_per_token\": 1e-324}}",
        "m: input_cost_per_token: a price above 0 but too small to tell from 0",
    ),
    (
        "{\"m\": {\"input_cost_per_token\": 1e-6, \"input_cost_per_token_above_200k_tokens\": 0.00001e-310}}",
        "m: input_cost_per_token_above_200k_tokens: a price above 0 but too small",
    ),
    (
        "{\"m\": {\"input_cost_per_token\": 2.5E-320}}",
        "m: input_cost_per_token: a price above 0 but too small",
    ),
    (
        "{\"m\": {\"input_cost_per_token\": 1e-6, \"input_cost_per_token_above_1m_tokens\": 2e-6}}",
        "m: input_cost_per_token_above_1m_tokens: a tier is written",
    ),
    (
        "{\"m\": {\"input_cost_per_token\": 1e-6, \"input_cost_per_token_above_k_tokens\": 2e-6}}",
        "a tier is written",
    ),
    (
        "{\"m\": {\"input_cost_per_token\": 1e-6, \"input_cost_per_token_above_+5k_tokens\": 2e-6}}",
        "a tier is written",
    ),
    (
        "{\"m\": {\"input_cost_per_token\": 1e-6, \"input_cost_per_token_above_99999999999999999k_tokens\": 2e-6}}",
        "a tier is written",
    ),
    (
        "{\"m\": {\"input_cost_per_token\": 1e-6, \"input_cost_per_token_above_1k_tokens\": 2e-6, \"input_cost_per_token_above_01k_tokens\": 3e-6}}",
        "m: input_cost_per_token_above_01k_tokens: a tier is written",
    ),
    (
        "{\"m\": {\"input_cost_per_token\": 1e-6, \"input_cost_per_token_above_200k_tokens\": true}}",
        "m: input_cost_per_token_above_200k_tokens: not a number",
    ),
    (
        "{\"m\": {\"input_cost_per_token_above_200k_tokens\": 2e-6}}",
        "m: a tier but no input_cost_per_token",
    ),
    ("{}", "no model has an input_cost_per_token"),
    (
        "{\"m\": {\"input_cost_per_token\": 1e-6}, \"m\": {\"input_cost_per_token\": 2e-6}}",
        "m appears twice in one object at line 1",
    ),
    (
        "{\"m\": {\"input_cost_per_token\": 1e-6, \"input_cost_per_token\": 2e-6}}",
        "input_cost_per_token appears twice in one object",
    ),
    (
        "{\"m\": {\"output_cost_per_token\": 1e-6}}",
        "no model has an input_cost_per_token",
    ),
];

#[test]
fn a_malformed_price_file_fails_naming_what_is_wrong() {
    for (text, wanted) in MALFORMED {
        let err = Prices::from_file(text, "~/p.json").expect_err(text);
        assert!(err.starts_with("price file ~/p.json: "), "{err}");
        assert!(err.contains(wanted), "{text}: {err}");
    }
}

/// A zero price is one, however it is written, and the smallest price an f64 holds
/// whole is kept; below that, prices would read as 0 or as each other.
#[test]
fn zero_and_the_smallest_whole_price_are_kept() {
    for zero in ["0", "0.0", "-0.0", "0e-400", "0.000E+5"] {
        let text = format!(r#"{{"m": {{"input_cost_per_token": {zero}}}}}"#);
        let p = Prices::from_file(&text, "p.json").expect(&text);
        assert_eq!(flat(&p, "m"), Some(0.0), "{zero}");
    }
    let p = Prices::from_file(r#"{"m": {"input_cost_per_token": 2.3e-308}}"#, "p.json")
        .expect("prices");
    assert!(flat(&p, "m").is_some_and(|usd| usd > 0.0));
}

/// Fields the prices do not use may hold any JSON value, a negative whole number
/// included, as price lists write -1 for an unknown limit.
#[test]
fn other_fields_of_any_json_type_are_read() {
    let p = Prices::from_file(
        r#"{"m": {"input_cost_per_token": 1e-6, "max_tokens": -1, "max_input_tokens": 8,
                  "supports_vision": false, "notes": null, "modes": ["chat"],
                  "ratio": 0.5}}"#,
        "p.json",
    )
    .expect("prices");
    assert_eq!(flat(&p, "m"), Some(1.0));
}

#[test]
fn a_price_is_the_decimal_the_file_gives_so_cents_round_as_written() {
    let p =
        Prices::from_file(r#"{"m": {"input_cost_per_token": 1e-7}}"#, "p.json").expect("prices");
    assert_eq!(flat(&p, "m"), Some(0.1));
    // 150,000 tokens est at US$0.10 per million: US$0.015, rounded to cents.
    let mut priced = Priced::default();
    priced.add(600_000, flat(&p, "m"));
    assert_eq!(priced.usd(), 0.02);
}

#[test]
fn priced_characters_sum_across_models_and_round_once() {
    let mut p = Priced::default();
    // The unpriced share is what the priced characters leave of the row's estimate.
    p.add(3, Some(8.0));
    p.add(3, Some(2.0));
    p.add(5, None);
    assert_eq!(p.usd(), 0.0);
    assert_eq!(p.unpriced_tokens(11), 1);
    let mut big = Priced::default();
    big.add(10_000, Some(8.0));
    big.add(20_000, Some(2.0));
    assert_eq!(big.usd(), 0.03);
    assert_eq!(big.unpriced_tokens(30_000), 0);
}

#[test]
fn fingerprint_hashes_unpriced_and_effective_tiered_models() {
    let mut models = HashMap::new();
    models.insert(
        "unpriced-model".to_owned(),
        Price {
            usd_per_mtok: None,
            above: Vec::new(),
            output: Rates::default(),
            effective: vec![EffectiveSchedule {
                effective_from: Timestamp::UNIX_EPOCH,
                usd_per_mtok: 3.0,
                above: vec![(200_000, 6.0)],
                output: Rates::default(),
            }],
        },
    );
    let prices = Prices {
        models,
        source: Source::Bundled,
    };
    let fp = prices.fingerprint();
    assert_eq!(fp.len(), 64);
    assert!(fp.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')));
}
