pub use hyprlayer_client::setup::{
    LeadChoice, parse_lead_harness, resolve_lead_choice, supported_lead_harnesses,
};
use hyprlayer_core::agent::{
    LeadRemoteControl, LeadSignIn, lead_support, remote_control_unavailable_detail,
};
use hyprlayer_models::{Harness, LeadView};
use hyprlayer_proto::Features;

pub const SWITCH_NOTE: &str = "Switching keeps the conversation.";

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RemoteControlDock {
    Hidden,
    Unavailable {
        tooltip: String,
    },
    Toggle {
        on: bool,
        url: Option<String>,
        supported: bool,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RemoteControlSetting {
    pub on: bool,
    pub available: bool,
    pub copy: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LeadSignInStep {
    InAppFlow,
    TerminalCommand(&'static str),
    HarnessSettings,
}

pub fn lead_options(features: &Features) -> Vec<(&'static str, &'static str)> {
    supported_lead_harnesses(features)
        .into_iter()
        .map(|h| (h.as_str(), h.display_name()))
        .collect()
}

fn remote_control_supported(harness: Harness) -> bool {
    lead_support(harness).remote_control == LeadRemoteControl::Supported
}

fn remote_control_provider() -> Harness {
    Harness::lead_harnesses()
        .find(|h| remote_control_supported(*h))
        .unwrap_or_default()
}

pub fn remote_control_dock(lead: &LeadView) -> RemoteControlDock {
    let sitting_supports = lead.session_harness.is_some_and(remote_control_supported);
    let url = lead.remote_control_url.clone().filter(|_| sitting_supports);
    match lead_support(lead.harness).remote_control {
        LeadRemoteControl::Supported => RemoteControlDock::Toggle {
            on: lead.remote_control,
            url,
            supported: true,
        },
        _ if lead.remote_control && sitting_supports => RemoteControlDock::Toggle {
            on: true,
            url,
            supported: false,
        },
        LeadRemoteControl::ShownUnavailable => RemoteControlDock::Unavailable {
            tooltip: remote_control_unavailable_detail(lead.harness),
        },
        LeadRemoteControl::Hidden if lead.remote_control => RemoteControlDock::Toggle {
            on: true,
            url: None,
            supported: false,
        },
        LeadRemoteControl::Hidden => RemoteControlDock::Hidden,
    }
}

pub fn remote_control_setting(lead: Option<&LeadView>) -> RemoteControlSetting {
    let provider = remote_control_provider();
    let Some(lead) = lead else {
        return RemoteControlSetting {
            on: false,
            available: true,
            copy: format!("Reach this Lead from the {} app.", provider.display_name()),
        };
    };
    let live_on = lead.remote_control && lead.session_harness.is_some_and(remote_control_supported);
    match lead_support(lead.harness).remote_control {
        LeadRemoteControl::Supported => RemoteControlSetting {
            on: lead.remote_control,
            available: true,
            copy: format!("Reach this Lead from the {} app.", provider.display_name()),
        },
        LeadRemoteControl::ShownUnavailable => RemoteControlSetting {
            on: live_on,
            available: live_on,
            copy: remote_control_unavailable_detail(lead.harness),
        },
        LeadRemoteControl::Hidden => RemoteControlSetting {
            on: live_on,
            available: live_on,
            copy: format!(
                "Needs the {} harness. This Lead runs on {}.",
                crate::format::harness_name(provider),
                crate::format::harness_name(lead.harness)
            ),
        },
    }
}

pub fn lead_sign_in_step(harness: Harness, features: Option<&Features>) -> LeadSignInStep {
    match lead_support(harness).sign_in {
        LeadSignIn::InAppFlow
            if features.is_none_or(|f| f.supports_lead_sign_in(harness.as_str())) =>
        {
            LeadSignInStep::InAppFlow
        }
        LeadSignIn::InAppFlow | LeadSignIn::None => LeadSignInStep::HarnessSettings,
        LeadSignIn::TerminalCommand(command) => LeadSignInStep::TerminalCommand(command),
    }
}
