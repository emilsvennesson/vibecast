use serde_json::{json, Value};
use vibecast_eme::{select, AccessError, Configuration, Profile, Requirement};

const SYSTEM: &str = "example.cdm";

fn config(value: Value) -> Configuration {
    serde_json::from_value(value).unwrap()
}

fn profile() -> Profile {
    Profile {
        key_system: SYSTEM.into(),
        configuration: config(json!({
            "initDataTypes":["cenc"],
            "audioCapabilities":[{"contentType":"audio/mp4; codecs=\"mp4a.40.2\"", "encryptionScheme":"cenc"}],
            "videoCapabilities":[{"contentType":"video/mp4; codecs=\"avc1.4d401e\"", "encryptionScheme":"cenc"}],
            "persistentState":"not-allowed",
            "distinctiveIdentifier":"not-allowed"
        })),
    }
}

fn audio() -> Configuration {
    config(json!({"audioCapabilities":[{"contentType":"audio/mp4;codecs=mp4a.40.2"}]}))
}

#[test]
fn invalid_arguments_are_distinct_from_unavailable_systems() {
    assert_eq!(
        select("", &[audio()], &[]),
        Err(AccessError::InvalidRequest)
    );
    assert_eq!(select(SYSTEM, &[], &[]), Err(AccessError::InvalidRequest));
    assert_eq!(
        select(SYSTEM, &[audio()], &[]),
        Err(AccessError::NotSupported)
    );
    for name in [
        "EXAMPLE.cdm",
        "example",
        "example.cdm.extra",
        " example.cdm",
    ] {
        assert_eq!(
            select(name, &[audio()], &[profile()]),
            Err(AccessError::NotSupported)
        );
    }
}

#[test]
fn prefer_first_supported_candidate_and_preserve_requested_formatting() {
    let candidate = config(json!({
        "label":"first", "initDataTypes":["unsupported","cenc"],
        "videoCapabilities":[{"contentType":"audio/mp4;codecs=mp4a.40.2"},
            {"contentType":" Video/MP4;  CODECS=\" avc1.4d401e \" "}],
        "audioCapabilities":[{"contentType":"audio/mp4;codecs=mp4a.40.2", "encryptionScheme":"cenc"}]
    }));
    let result = select(
        SYSTEM,
        &[Configuration::default(), candidate.clone(), audio()],
        &[profile()],
    )
    .unwrap();
    assert_eq!(result.label, "first");
    assert_eq!(result.init_data_types, ["cenc"]);
    assert_eq!(result.video_capabilities, candidate.video_capabilities[1..]);
    assert_eq!(result.audio_capabilities, candidate.audio_capabilities);
    assert_eq!(result.session_types, ["temporary"]);
    assert_eq!(result.distinctive_identifier, Requirement::NotAllowed);
    assert_eq!(result.persistent_state, Requirement::NotAllowed);
}

#[test]
fn unsupported_combinations_do_not_borrow_capabilities_from_another_profile() {
    let combined = profile().configuration;
    let mut video = profile();
    video.configuration.audio_capabilities.clear();
    let mut sound = profile();
    sound.configuration.video_capabilities.clear();
    assert_eq!(
        select(SYSTEM, &[combined], &[video, sound]),
        Err(AccessError::NotSupported)
    );
}

#[test]
fn reject_unsupported_data_scheme_robustness_and_malformed_mime() {
    for capability in [
        json!({"contentType":"video/mp4;codecs=AVC1.4D401E"}),
        json!({"contentType":"video/mp4;codecs=avc1.4d401e;other=foo"}),
        json!({"contentType":"video/mp4"}),
        json!({"contentType":"video/mp4;codecs=avc1.4d401e","robustness":"hardware"}),
        json!({"contentType":"video/mp4;codecs=avc1.4d401e","encryptionScheme":"cbcs"}),
    ] {
        let request = config(json!({"videoCapabilities":[capability]}));
        assert_eq!(
            select(SYSTEM, &[request], &[profile()]),
            Err(AccessError::NotSupported)
        );
    }
    let mut request = audio();
    request.init_data_types = vec!["webm".into()];
    assert_eq!(
        select(SYSTEM, std::slice::from_ref(&request), &[profile()]),
        Err(AccessError::NotSupported)
    );
    request.init_data_types.clear();
    request.audio_capabilities.push(Default::default());
    assert_eq!(
        select(SYSTEM, &[request], &[profile()]),
        Err(AccessError::NotSupported)
    );
}

#[test]
fn persistent_sessions_require_storage_and_explicit_support() {
    let mut request = audio();
    request.session_types = vec!["persistent-license".into()];
    let mut offered = profile();
    let check = |request: &Configuration, profile: &Profile| {
        select(
            SYSTEM,
            std::slice::from_ref(request),
            std::slice::from_ref(profile),
        )
    };
    assert_eq!(check(&request, &offered), Err(AccessError::NotSupported));
    offered
        .configuration
        .session_types
        .push("persistent-license".into());
    assert_eq!(check(&request, &offered), Err(AccessError::NotSupported));
    offered.configuration.persistent_state = Requirement::Required;
    assert_eq!(
        check(&request, &offered).unwrap().persistent_state,
        Requirement::Required
    );
    request.persistent_state = Requirement::NotAllowed;
    assert_eq!(check(&request, &offered), Err(AccessError::NotSupported));
}

#[test]
fn optional_is_not_consent_to_use_identifiers() {
    let mut request = audio();
    request.distinctive_identifier = Requirement::Required;
    let mut offered = profile();
    offered.configuration.distinctive_identifier = Requirement::Optional;
    assert_eq!(
        select(
            SYSTEM,
            std::slice::from_ref(&request),
            std::slice::from_ref(&offered)
        ),
        Err(AccessError::NotSupported)
    );
    offered.configuration.distinctive_identifier = Requirement::Required;
    assert_eq!(
        select(SYSTEM, &[request], &[offered])
            .unwrap()
            .distinctive_identifier,
        Requirement::Required
    );
}

#[test]
fn capability_order_breaks_ties_between_joint_profiles_video_first() {
    let mut secure = profile();
    secure.configuration.video_capabilities[0].robustness = "secure".into();
    secure.configuration.audio_capabilities[0].robustness = "secure".into();
    let mut candidate = profile().configuration;
    candidate
        .video_capabilities
        .insert(0, secure.configuration.video_capabilities[0].clone());
    candidate
        .audio_capabilities
        .extend(secure.configuration.audio_capabilities.clone());
    let profiles = [profile(), secure.clone()];
    let pick = |candidate: &Configuration| {
        select(SYSTEM, std::slice::from_ref(candidate), &profiles).unwrap()
    };
    assert_eq!(pick(&candidate), secure.configuration);
    candidate.video_capabilities.reverse();
    candidate.audio_capabilities.reverse();
    assert_eq!(pick(&candidate), profile().configuration);
    candidate.video_capabilities.clear();
    assert_eq!(
        pick(&candidate).audio_capabilities,
        secure.configuration.audio_capabilities
    );
}

#[test]
fn keep_jointly_supported_fallbacks_without_skipping_an_earlier_candidate() {
    let mut broader = profile();
    let mut extra = broader.configuration.video_capabilities[0].clone();
    extra.robustness = "secure".into();
    broader.configuration.video_capabilities.push(extra);
    let mut candidate = broader.configuration.clone();
    candidate.label = "preferred".into();
    let selected = select(SYSTEM, &[candidate.clone(), audio()], &[profile(), broader]).unwrap();
    assert_eq!(selected, candidate);
}

#[test]
fn keep_all_supported_initialization_types_on_the_selected_profile() {
    let mut both = profile();
    both.configuration.init_data_types.push("keyids".into());
    let request = both.configuration.clone();
    let result = select(SYSTEM, &[request], &[profile(), both]).unwrap();
    assert_eq!(result.init_data_types, ["cenc", "keyids"]);
}

#[test]
fn avc_hex_digits_match_without_folding_sample_entry_names_or_changing_requests() {
    for entry in ["avc1", "avc3"] {
        let mut offered = profile();
        offered.configuration.video_capabilities[0].content_type =
            format!("video/mp4; codecs={entry}.4d401e");
        let request = config(json!({"videoCapabilities":[
            {"contentType":format!("video/mp4; codecs={}.4D401E",entry.to_uppercase())},
            {"contentType":format!("video/mp4; codecs={entry}.4D401F")},
            {"contentType":format!("video/mp4; codecs={entry}.4D401E")}
        ]}));
        let result = select(SYSTEM, std::slice::from_ref(&request), &[offered]).unwrap();
        assert_eq!(result.video_capabilities, request.video_capabilities[2..]);
    }
}
