//! `vsa doctor`: plain-language status and what to fix. Key variables are
//! reported by name only; values are never read beyond "is it set".

use std::time::Duration;

use vsa_macos::Permissions;
use vsa_models::{ModelConfig, key_envs};

use crate::args::DoctorArgs;
use crate::wiring;

/// What doctor found, gathered first so the advice is a pure function.
#[derive(Clone, Debug, Default)]
pub struct Findings {
    pub macos: bool,
    pub perms: Permissions,
    /// Accessibility as the AX crate sees it.
    pub ax_trusted: bool,
    pub displays: usize,
    /// (vendor, variable name, set?)
    pub keys: Vec<(String, String, bool)>,
    pub provider: String,
    pub provider_missing: Option<String>,
    pub decider: String,
    pub decider_missing: Option<String>,
    pub stt: Option<String>,
    pub stt_missing: Option<String>,
}

const SETTINGS: &str = "System Settings > Privacy & Security";

/// Plain-word fixes. Empty means nothing to fix.
pub fn fixes(f: &Findings) -> Vec<String> {
    let mut out = Vec::new();
    if !f.macos {
        out.push(format!(
            "This system ({}) cannot capture the screen or post input: vsa acts on macOS only. \
             Dry runs work here with --frames a.png b.png, and vsa parse shows the events a \
             command maps to.",
            std::env::consts::OS
        ));
    } else {
        if !f.perms.screen_recording {
            out.push(format!(
                "Screen Recording is off, so the planner gets no frames. Run vsa doctor \
                 --request, turn on your terminal app in {SETTINGS} > Screen & System Audio \
                 Recording, then quit and reopen it."
            ));
        }
        if !(f.perms.accessibility || f.ax_trusted) {
            out.push(format!(
                "Accessibility is off, so live runs cannot press or type, and background mode \
                 cannot read controls. Turn on your terminal app in {SETTINGS} > \
                 Accessibility, then reopen it."
            ));
        }
        if f.perms.input_monitoring == Some(false) {
            out.push(format!(
                "Input Monitoring is off, so Esc twice (the kill switch) cannot work and live \
                 runs will refuse to start. Turn it on in {SETTINGS} > Input Monitoring \
                 (vsa doctor --request lists this terminal there)."
            ));
        }
        if f.perms.microphone == Some(false) {
            out.push(format!(
                "The microphone is blocked (only needed for --voice). Turn it on in \
                 {SETTINGS} > Microphone."
            ));
        }
        if f.displays == 0 {
            out.push("No display was found to capture.".to_owned());
        }
    }
    if let Some(env) = &f.provider_missing {
        out.push(format!(
            "The planner {} needs {env}, which is not set. Set it (export {env}=...), choose \
             another --provider, or try the offline demo: vsa run --provider fake:demo \
             --frames a.png --text hi",
            f.provider
        ));
    }
    if let (Some(stt), Some(env)) = (&f.stt, &f.stt_missing) {
        out.push(format!(
            "The speech-to-text model {stt} needs {env}, which is not set."
        ));
    }
    out
}

/// Things that work but could be better.
pub fn notes(f: &Findings) -> Vec<String> {
    let mut out = Vec::new();
    if let Some(env) = &f.decider_missing {
        out.push(format!(
            "The decider {} has no key ({env} is not set), so runs use the offline 'local' \
             decider. That works; set {env} for better risk and done checks.",
            f.decider
        ));
    }
    if f.stt.is_none() {
        out.push(
            "No --stt chosen: voice input needs one (e.g. --stt openai:gpt-4o-mini-transcribe)."
                .into(),
        );
    }
    out
}

/// `--request`: ask macOS for each permission so this terminal is listed
/// in System Settings. Prompts appear at most once per app.
fn request_permissions() {
    if !cfg!(target_os = "macos") {
        println!(
            "--request: nothing to ask for on {}.\n",
            std::env::consts::OS
        );
        return;
    }
    println!("Asking macOS for permissions (grants take effect after reopening the terminal):");
    let said = |ok: bool| {
        if ok {
            "granted"
        } else {
            "asked: answer in System Settings"
        }
    };
    println!(
        "  Screen Recording   {}",
        said(vsa_macos::request_screen_recording())
    );
    println!(
        "  Accessibility      {}",
        said(vsa_macos::request_accessibility())
    );
    println!(
        "  Input Monitoring   {}",
        said(vsa_macos::request_input_monitoring())
    );
    let mic = match vsa_macos::request_microphone(Duration::ZERO) {
        Some(true) => "granted",
        Some(false) => "denied: turn it on in System Settings > Privacy & Security > Microphone",
        None => "asked: answer the prompt",
    };
    println!("  Microphone         {mic}\n");
}

fn yes_no(v: bool) -> &'static str {
    if v { "ok" } else { "MISSING" }
}

fn maybe(v: Option<bool>) -> &'static str {
    match v {
        Some(true) => "ok",
        Some(false) => "MISSING",
        None => "unknown",
    }
}

fn gather(args: &DoctorArgs, cfg: &ModelConfig) -> Findings {
    let present = |n: &str| wiring::env_is_set(n);
    let keys = key_envs(cfg)
        .into_iter()
        .map(|(vendor, env)| {
            let set = present(&env);
            (vendor, env, set)
        })
        .collect();
    let m = &args.models;
    let decider = m
        .decider
        .clone()
        .unwrap_or_else(|| vsa_models::default_decider_for(&m.provider));
    Findings {
        macos: cfg!(target_os = "macos"),
        perms: vsa_macos::permissions(),
        ax_trusted: vsa_macos_ax::is_trusted(false),
        displays: vsa_macos::displays().len(),
        keys,
        provider: m.provider.clone(),
        provider_missing: wiring::missing_key_env(&m.provider, cfg, &present),
        decider_missing: wiring::missing_key_env(&decider, cfg, &present),
        decider,
        stt: m.stt.clone(),
        stt_missing: m
            .stt
            .as_deref()
            .and_then(|s| wiring::missing_key_env(s, cfg, &present)),
    }
}

pub fn run(args: &DoctorArgs) -> u8 {
    let cfg = match wiring::model_config(&args.models) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("vsa: {e}");
            return 1;
        }
    };
    if args.request {
        request_permissions();
    }
    let f = gather(args, &cfg);
    println!(
        "vsa {} doctor ({})\n",
        env!("CARGO_PKG_VERSION"),
        std::env::consts::OS
    );

    println!("Permissions (granted to the app that runs this terminal):");
    if f.macos {
        println!(
            "  Screen Recording   {:<8} capture",
            yes_no(f.perms.screen_recording)
        );
        println!(
            "  Accessibility      {:<8} live input, background mode",
            yes_no(f.perms.accessibility || f.ax_trusted)
        );
        println!(
            "  Input Monitoring   {:<8} Esc twice, stop on touch",
            maybe(f.perms.input_monitoring)
        );
        println!(
            "  Microphone         {:<8} --voice",
            maybe(f.perms.microphone)
        );
    } else {
        println!("  not available: screen capture, input, the input tap, the overlay and the");
        println!(
            "  microphone are macOS only (unsupported on {})",
            std::env::consts::OS
        );
    }

    println!("\nDisplays:");
    let displays = vsa_macos::displays();
    if displays.is_empty() {
        println!(
            "  none found{}",
            if f.macos { "" } else { " (unsupported here)" }
        );
    }
    for d in &displays {
        println!(
            "  id {}: origin ({:.0},{:.0}) {:.0}x{:.0} pt @{}x",
            d.display_id, d.origin_x, d.origin_y, d.width_pt, d.height_pt, d.scale
        );
    }
    if let Some(p) = vsa_macos::cursor_position() {
        println!("  cursor at ({:.0},{:.0})", p.x, p.y);
    }

    println!("\nAPI keys (variable names only; values are never printed):");
    for (vendor, env, set) in &f.keys {
        println!(
            "  {vendor:<11} {env:<26} {}",
            if *set { "set" } else { "not set" }
        );
    }

    println!("\nSelected models:");
    let status = |missing: &Option<String>| match missing {
        Some(env) => format!("needs {env} (not set)"),
        None => "ready".to_owned(),
    };
    println!("  planner  {}  {}", f.provider, status(&f.provider_missing));
    println!(
        "  decider  {}  {}",
        f.decider,
        match &f.decider_missing {
            Some(env) => format!("needs {env} (not set): runs fall back to 'local'"),
            None => "ready".to_owned(),
        }
    );
    match &f.stt {
        Some(s) => println!("  stt      {s}  {}", status(&f.stt_missing)),
        None => println!("  stt      none (only needed for voice)"),
    }

    println!(
        "\nRun logs (--log-dir, default ./runs) hold what the agent read on screen and what it \
         typed. Keep them out of synced or shared folders, and delete them when done."
    );
    for n in notes(&f) {
        println!("\nNote: {n}");
    }
    let todo = fixes(&f);
    if todo.is_empty() {
        println!(
            "\nAll good. Try a dry run first (nothing is posted): vsa run --text \"open the Downloads folder\""
        );
    } else {
        println!("\nTo fix ({}):", todo.len());
        for (i, fix) in todo.iter().enumerate() {
            println!("  {}. {fix}", i + 1);
        }
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mac_ok() -> Findings {
        Findings {
            macos: true,
            perms: Permissions {
                screen_recording: true,
                accessibility: true,
                input_monitoring: Some(true),
                microphone: Some(true),
            },
            ax_trusted: true,
            displays: 1,
            provider: "anthropic:m".into(),
            decider: "local".into(),
            stt: Some("fake:hi".into()),
            ..Findings::default()
        }
    }

    #[test]
    fn nothing_to_fix_when_all_is_granted() {
        assert!(fixes(&mac_ok()).is_empty());
        assert!(notes(&mac_ok()).is_empty());
    }

    #[test]
    fn each_missing_permission_gets_its_own_fix() {
        let mut f = mac_ok();
        f.perms.screen_recording = false;
        f.perms.accessibility = false;
        f.ax_trusted = false;
        f.perms.input_monitoring = Some(false);
        let all = fixes(&f).join("\n");
        assert_eq!(fixes(&f).len(), 3);
        for pane in [
            "Screen & System Audio Recording",
            "> Accessibility",
            "Input Monitoring",
        ] {
            assert!(all.contains(pane), "{pane}: {all}");
        }
    }

    #[test]
    fn missing_planner_key_names_the_variable_and_the_demo() {
        let mut f = mac_ok();
        f.provider_missing = Some("ANTHROPIC_API_KEY".into());
        let all = fixes(&f).join("\n");
        assert!(
            all.contains("ANTHROPIC_API_KEY") && all.contains("fake:demo"),
            "{all}"
        );
    }

    #[test]
    fn missing_decider_key_is_a_note_not_a_fix() {
        let mut f = mac_ok();
        f.decider_missing = Some("ANTHROPIC_API_KEY".into());
        assert!(fixes(&f).is_empty());
        assert!(notes(&f)[0].contains("'local'"));
    }

    #[test]
    fn other_systems_are_told_what_is_unsupported() {
        let f = Findings {
            macos: false,
            ..mac_ok()
        };
        let all = fixes(&f).join("\n");
        assert!(
            all.contains("macOS only") && all.contains("--frames"),
            "{all}"
        );
    }
}
