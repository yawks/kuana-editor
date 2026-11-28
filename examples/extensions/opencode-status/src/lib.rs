wit_bindgen::generate!({ path: "wit", world: "extension" });

use kuana::extension::{
    host,
    types::{Card, Gauge, Status, Tone},
};
use serde_json::Value;

struct OpenCodeStatus;

/// Name of the repeating refresh timer.
const REFRESH_TIMER: &str = "refresh";
/// How often the status re-reads the account and quota cache, in seconds.
const REFRESH_SECONDS: u32 = 60;

fn snapshot() -> Result<Value, String> {
    let out = host::run_process(
        "node",
        &[
            "--disable-warning=ExperimentalWarning".into(),
            "status.mjs".into(),
            host::settings(),
        ],
        Some("runtime"),
    )?;
    let value: Value = serde_json::from_str(&out.stdout)
        .map_err(|_| "Cannot start status helper. Node.js 22.13+ is required.".to_string())?;
    if let Some(error) = value["error"].as_str() {
        return Err(error.into());
    }
    if out.status != 0 {
        return Err("OpenCode status helper failed.".into());
    }
    Ok(value)
}

fn percent(window: &Value) -> String {
    window["remaining"]
        .as_f64()
        .map(|p| format!("{p:.0}%"))
        .unwrap_or("unavailable".into())
}

fn gauge(window: &Value) -> Gauge {
    let percent = window["remaining"].as_f64();
    let reference = window["reference"].as_f64();
    Gauge {
        label: window["window"]
            .as_str()
            .unwrap_or("Quota")
            .replace("Weekly", "7d"),
        percent,
        reference,
        detail: Some(format!(
            "Resets {}{}",
            window["reset"].as_str().unwrap_or("unknown"),
            reference.map(|r| format!(" · Linear pace: {r:.0}% remaining")).unwrap_or_default()
        )),
        tone: match percent {
            Some(p) if p < 20.0 => Tone::Error,
            Some(p) if p < 50.0 => Tone::Warning,
            Some(_) => Tone::Success,
            None => Tone::Muted,
        },
    }
}

fn update(details: bool) -> Result<(), String> {
    let result = snapshot();
    let data = match result {
        Ok(data) => data,
        Err(error) => {
            host::set_status(
                "account",
                Some(&Status {
                    text: "OpenCode: unavailable".into(),
                    icon: Some("triangle-alert".into()),
                    tone: Tone::Warning,
                    tooltip: Some(error.clone()),
                }),
            );
            return if details { Err(error) } else { Ok(()) };
        }
    };
    let accounts = data["accounts"]
        .as_array()
        .ok_or("Invalid accounts report")?;
    let active = data["active"].as_str();
    let age = data["ageSeconds"].as_u64();
    let age_label = age
        .map(|s| format!("{} min ago", s / 60))
        .unwrap_or("unknown".into());
    let stale = age.is_none_or(|s| s > 600) || data["providerStatus"] != "ok" || data["fromCache"] == true;
    let mut text = active.unwrap_or("OpenCode: no active account").to_string();
    let mut tooltip = format!(
        "OpenCode global OpenAI account: {}\nQuotas checked {age_label}.\nClick for all accounts. A session may override this account.",
        active.unwrap_or("unknown")
    );
    if let Some(error) = data["quotaError"].as_str() {
        tooltip.push_str(&format!("\n{error}"));
    }
    let mut gauges = Vec::new();
    if let Some(account) = active.and_then(|_| accounts.iter().find(|a| a["active"] == true)) {
        if let Some(windows) = account["windows"].as_array() {
            for window in windows {
                let name = window["window"].as_str().unwrap_or("Quota");
                tooltip.push_str(&format!(
                    "\n{name}: {} remaining; resets {}",
                    percent(window),
                    window["reset"].as_str().unwrap_or("unknown")
                ));
                if let Some(reference) = window["reference"].as_f64() {
                    tooltip.push_str(&format!("; linear pace: {reference:.0}% remaining"));
                    if let Some(remaining) = window["remaining"].as_f64() {
                        tooltip.push_str(&format!(" ({:+.0} percentage points)", remaining - reference));
                    }
                }
                if name == "5h" || name == "Weekly" {
                    gauges.push(gauge(window));
                }
            }
        }
    }
    if stale {
        text.push_str(" · cached");
    }
    host::set_status_gauges(
        "account",
        Some(&Status {
            text,
            icon: Some("key".into()),
            tone: if stale { Tone::Warning } else { Tone::Normal },
            tooltip: Some(tooltip),
        }),
        &gauges,
    );
    if details {
        let cards: Vec<Card> = accounts
            .iter()
            .map(|account| {
                let windows = account["windows"].as_array();
                Card {
                    title: format!(
                        "OpenAI · {}",
                        account["label"].as_str().unwrap_or("Unknown")
                    ),
                    highlighted: account["active"] == true,
                    detail: Some(if windows.is_none_or(|w| w.is_empty()) {
                        "Quotas unavailable".into()
                    } else {
                        format!("Remaining · checked {age_label}")
                    }),
                    gauges: windows
                        .map(|w| w.iter().map(gauge).collect())
                        .unwrap_or_default(),
                }
            })
            .collect();
        host::show_cards(
            "quotas",
            Some(&format!("OpenCode · quotas checked {age_label}")),
            &cards,
        );
    }

    Ok(())
}

impl Guest for OpenCodeStatus {
    fn activate() -> Result<(), String> {
        std::fs::create_dir_all("runtime").map_err(|e| e.to_string())?;
        std::fs::write("runtime/status.mjs", include_str!("../status.mjs"))
            .map_err(|e| e.to_string())?;
        std::fs::write("runtime/fresh.mjs", include_str!("../fresh.mjs"))
            .map_err(|e| e.to_string())?;
        // Refresh on our own schedule instead of relying solely on
        // `project-opened` reaching us after activation.
        host::set_timer(REFRESH_TIMER, REFRESH_SECONDS, true);
        // The triggering command/event paints immediately; do not fetch twice.
        Ok(())
    }
    fn children(_: String, _: Option<String>) -> Result<Vec<TreeItem>, String> {
        Ok(Vec::new())
    }
    fn run_command(command: String, _: Option<String>) -> Result<(), String> {
        // Keep the repeating refresh alive across manual refreshes.
        host::set_timer(REFRESH_TIMER, REFRESH_SECONDS, true);
        update(command == "details")
    }
    fn on_event(event: Event) -> Result<(), String> {
        // A repeating timer schedules its next tick after our answer. Replacing
        // it during its callback would cancel that timer's waiting task.
        if event.name != "timer" {
            host::set_timer(REFRESH_TIMER, REFRESH_SECONDS, true);
        }
        let _ = update(false);
        Ok(())
    }
}

export!(OpenCodeStatus);
