use feder_core::{
    cleanup::{CleanupRuntime, format_federfine_prompt, format_standard_user_message},
    settings::{CleanupProviderKind, CleanupSettings, Settings},
};
use std::path::PathBuf;
use tokio_util::sync::CancellationToken;

#[test]
fn federfine_prompt_contract_is_single_line_sorted_json_with_newline() {
    let prompt = format_federfine_prompt(
        "Wir brauchen 3, ach nee, doch 4 Instanzen",
        &["Feder".into(), "Wayland".into()],
    );
    assert!(prompt.ends_with('\n'));
    assert_eq!(prompt.lines().count(), 1);
    assert_eq!(
        prompt,
        "{\"raw\":\"Wir brauchen 3, ach nee, doch 4 Instanzen\",\"terms\":[\"Feder\",\"Wayland\"]}\n"
    );
}

#[test]
fn standard_user_message_includes_terms_only_when_present() {
    assert_eq!(format_standard_user_message("hello", &[]), "hello");
    assert_eq!(
        format_standard_user_message("hello", &["Feder".into()]),
        "Preferred terms: Feder\n\nTranscript:\nhello"
    );
}

#[test]
fn cleanup_settings_defaults_and_validation() {
    let store = tempfile::tempdir().unwrap();
    let path = store.path().join("settings.json");

    // Legacy settings without `cleanup` field load cleanly with disabled defaults.
    let legacy = serde_json::json!({
        "model_profile": "large_v3_turbo",
        "input_name": null,
        "model_path": store.path().join("model.bin"),
        "native_lib_dir": store.path().join("lib"),
        "preferred_hold": "F2"
    });
    std::fs::write(&path, legacy.to_string()).unwrap();
    let loaded = Settings::load(&path, store.path()).unwrap();
    assert!(!loaded.cleanup.enabled);
    assert_eq!(
        loaded.cleanup.provider,
        CleanupProviderKind::ManagedFederfine
    );
    assert_eq!(loaded.cleanup.managed.variant, "q4_k_m");

    // Invalid variant is rejected.
    let mut bad = CleanupSettings::default();
    bad.managed.variant = "q2_k".into();
    assert!(bad.validate().is_err());

    // Relative custom GGUF path is rejected.
    let mut bad_path = CleanupSettings::default();
    bad_path.custom_gguf.model_path = Some(PathBuf::from("relative/model.gguf"));
    assert!(bad_path.validate().is_err());

    // Invalid API key env name is rejected.
    let mut bad_env = CleanupSettings::default();
    bad_env.openai_compat.api_key_env = Some("sk-secret-value-not-env-name".into());
    assert!(bad_env.validate().is_err());
}

#[tokio::test]
async fn cleanup_runtime_reports_missing_managed_model_without_panicking() {
    let store = tempfile::tempdir().unwrap();
    let runtime = CleanupRuntime::new(store.path().to_path_buf());
    let settings = CleanupSettings {
        enabled: true,
        provider: CleanupProviderKind::ManagedFederfine,
        ..Default::default()
    };

    let health = runtime.health_check(&settings).await;
    assert!(health.is_err());

    let res = runtime
        .cleanup(&settings, "test", vec![], CancellationToken::new())
        .await;
    assert!(res.is_err());

    // Prewarm must be a safe no-op when disabled or when the managed model is absent.
    runtime.prewarm(&CleanupSettings::default()).await;
    runtime.prewarm(&settings).await;
}

#[test]
fn recognition_settings_use_greedy_for_turbo_and_validate_beam_range() {
    use feder_core::protocol::{RecognitionModel, RecognitionSettings};

    let model_path = PathBuf::from("/tmp/model.bin");
    let baseline = RecognitionSettings::for_model(RecognitionModel::LargeV3, model_path.clone());
    assert_eq!(baseline.beam_size, 5);
    assert!(baseline.validate().is_ok());

    let turbo = RecognitionSettings::for_model(RecognitionModel::LargeV3Turbo, model_path.clone());
    assert_eq!(turbo.beam_size, 1);
    assert!(turbo.validate().is_ok());

    let turbo_q8 =
        RecognitionSettings::for_model(RecognitionModel::LargeV3TurboQ8_0, model_path.clone());
    assert_eq!(turbo_q8.beam_size, 1);
    assert!(turbo_q8.validate().is_ok());

    let mut invalid_zero = turbo.clone();
    invalid_zero.beam_size = 0;
    assert!(invalid_zero.validate().is_err());

    let mut invalid_high = turbo;
    invalid_high.beam_size = 6;
    assert!(invalid_high.validate().is_err());
}
