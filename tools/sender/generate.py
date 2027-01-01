"""Generate a review-only SDK module and synthetic replay inputs from local JS."""

import argparse
import json
import re
from pathlib import Path
from string import Template

PROVIDER = Template("""//! Review before registration. Implement resolution and custom messages first.
#![forbid(unsafe_code)]
use std::sync::Arc;
use async_trait::async_trait;
use vibecast_sdk::{
    AppContext, AppManifest, AppProvider, AppSession, AppSettingsSchema,
    LaunchCredentials, LaunchError, LoadRequest, MediaResolveError, PlaybackMedia,
};

pub struct Provider;
struct Session;

#[async_trait]
impl AppProvider for Provider {
    fn manifest(&self) -> AppManifest {
        let key = "receiver_$key";
        let name = "Receiver $id";
        let settings = AppSettingsSchema::with_display_name(key, name, vec![$flags])
            .expect("valid receiver settings");
        AppManifest::new(key, &["$id"], name, settings)
            .with_namespaces(&$namespaces)
    }

    async fn launch(
        &self, _: &AppContext, _: LaunchCredentials,
    ) -> Result<Arc<dyn AppSession>, LaunchError> {
        Ok(Arc::new(Session))
    }
}

#[async_trait]
impl AppSession for Session {
    async fn resolve_media(
        &self, _: &AppContext, _: &LoadRequest,
    ) -> Result<PlaybackMedia, MediaResolveError> {
        Err(MediaResolveError::invalid_request("UNIMPLEMENTED_RECEIVER"))
    }
}
""")

FLAG = Template("""
    vibecast_sdk::SettingDescriptor::Boolean {
        key: "$key".into(),
        label: "$label".into(),
        description: None,
        scope: vibecast_sdk::SettingScope::AppPlayer,
        default: false,
    },
""")


def generate(app, source, output, flags):
    if not re.fullmatch(r"[A-F0-9]{8}", app):
        raise ValueError("expected an eight-digit hex app ID")
    if any(not re.fullmatch(r"[a-z][a-z0-9_]{0,40}", key) for key in flags):
        raise ValueError("invalid setting key")
    # Never echo arbitrary literals, imports, message values or source lines.
    namespaces = sorted(
        {
            ns
            for ns in re.findall(
                r"""["'](urn:x-cast:[A-Za-z0-9_.-]{1,117})["']""", source
            )
            if not ns.startswith("urn:x-cast:com.google.cast.")
        }
    )
    callbacks = [
        name
        for name in (
            "setMessageInterceptor",
            "addEventListener",
            "addCustomMessageListener",
            "setMediaUrlResolver",
            "setPlaybackConfig",
        )
        if re.search(rf"\b{name}\s*\(", source)
    ]
    report = {
        "app": app,
        "namespaces": namespaces,
        "callbacks": callbacks,
        "importCount": len(re.findall(r"\bimport\b", source)),
        "unresolved": [
            "computed namespaces and imports",
            "message handling",
            "authentication and media lookup",
            "playback configuration and settings behavior",
        ],
    }
    provider = PROVIDER.substitute(
        key=app.lower(),
        id=app,
        namespaces=json.dumps(namespaces),
        flags="".join(
            FLAG.substitute(key=k, label=k.replace("_", " ").capitalize())
            for k in sorted(set(flags))
        ),
    )
    output.mkdir()
    (output / "lib.rs").write_text(provider)
    fixtures = {
        "review": report,
        "load": {
            "type": "LOAD",
            "media": {"contentId": "fixture", "contentType": "audio/wav"},
            "autoplay": True,
        },
    }
    for kind in ("SETUP_INFO", "START", "GET_STATUS"):
        if re.search(rf"""["']{kind}["']""", source):
            fixtures[kind.lower()] = {"type": kind}
    for name, data in fixtures.items():
        (output / f"{name}.json").write_text(json.dumps(data, indent=2) + "\n")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("app")
    parser.add_argument("output", type=Path)
    parser.add_argument("scripts", nargs="+", type=Path)
    parser.add_argument("--flag", action="append", default=[])
    args = parser.parse_args()
    generate(
        args.app.upper(),
        "\n".join(p.read_text() for p in args.scripts),
        args.output,
        args.flag,
    )
