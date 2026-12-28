use serde::{Deserialize, Serialize};

use crate::agent::Harness;

// WHY: an unknown word reads as the variant that sends or starts nothing without the user.
macro_rules! vocabulary {
    ($name:ident, unknown reads as $unknown:ident, { $($variant:ident = $text:literal),+ $(,)? }) => {
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
        #[serde(rename_all = "snake_case")]
        pub enum $name {
            $($variant),+
        }

        impl $name {
            pub fn try_parse(s: &str) -> Option<Self> {
                match s {
                    $($text => Some(Self::$variant),)+
                    _ => None,
                }
            }

            pub fn parse(s: &str) -> Self {
                Self::try_parse(s).unwrap_or(Self::$unknown)
            }

            pub fn as_str(self) -> &'static str {
                match self {
                    $(Self::$variant => $text),+
                }
            }
        }
    };
}

vocabulary!(LeadMessageKind, unknown reads as Message, {
    Message = "message",
    Handover = "handover",
    Report = "report",
});

vocabulary!(LeadMessageState, unknown reads as Waiting, {
    Waiting = "waiting",
    Sending = "sending",
    Delivered = "delivered",
    Declined = "declined",
});

vocabulary!(LeadHandoverState, unknown reads as SentBack, {
    Offered = "offered",
    SentBack = "sent_back",
    Accepted = "accepted",
    Done = "done",
    Blocked = "blocked",
    Declined = "declined",
    Removed = "removed",
});

vocabulary!(LeadReviewReason, unknown reads as Marked, {
    Modes = "modes",
    Marked = "marked",
    SentBack = "sent_back",
    Unattended = "unattended",
});

vocabulary!(LeadRisk, unknown reads as Secrets, {
    Release = "release",
    DataLoss = "data_loss",
    ForcePush = "force_push",
    Secrets = "secrets",
});

vocabulary!(LeadEvent, unknown reads as Undelivered, {
    Accepted = "accepted",
    SentBack = "sent_back",
    Declined = "declined",
    Done = "done",
    Blocked = "blocked",
    Removed = "removed",
    UserApproved = "user_approved",
    UserDeclined = "user_declined",
    Undelivered = "undelivered",
});

vocabulary!(LeadHandoverUpdate, unknown reads as NeedsUser, {
    Accepted = "accepted",
    NeedsUser = "needs_user",
    Declined = "declined",
    Done = "done",
    Blocked = "blocked",
});

vocabulary!(LeadReviewDecision, unknown reads as Decline, {
    Approve = "approve",
    ApproveThread = "approve_thread",
    Decline = "decline",
});
pub const LEAD_UNATTENDED_MAX: u32 = 20;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LeadMessage {
    pub id: String,
    pub thread_id: String,
    pub kind: LeadMessageKind,
    pub from: String,
    pub to: String,
    pub reply_to: Option<String>,
    pub title: Option<String>,
    pub summary: String,
    pub text: String,
    pub risks: Vec<LeadRisk>,
    pub state: LeadMessageState,
    pub review: Option<LeadReviewReason>,
    pub handover: Option<LeadHandover>,
    pub approved: bool,
    pub event: Option<LeadEvent>,
    pub reason: Option<String>,
    pub created_at: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LeadHandover {
    pub state: LeadHandoverState,
    pub reason: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LeadThread {
    pub brief: LeadThreadBrief,
    pub messages: Vec<LeadMessage>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LeadThreadBrief {
    pub id: String,
    pub subject: String,
    pub parties: [LeadParty; 2],
    pub allowed: bool,
    pub waiting: u32,
    pub handover: Option<LeadHandoverState>,
    #[serde(default)]
    pub active_handover: bool,
    pub working: bool,
    #[serde(default)]
    pub last_seq: i64,
    pub updated_at: f64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LeadParty {
    pub name: String,
    pub path: Option<String>,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LeadPeer {
    pub project: String,
    pub harness: Harness,
    pub running: bool,
    pub threads: Vec<LeadThreadBrief>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LeadMessageDraft {
    #[serde(default)]
    pub project: Option<String>,
    #[serde(default)]
    pub thread_id: Option<String>,
    #[serde(default)]
    pub reply_to: Option<String>,
    pub summary: String,
    #[serde(default)]
    pub text: Option<String>,
    #[serde(default)]
    pub file: Option<String>,
    #[serde(default)]
    pub risks: Vec<LeadRisk>,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub replaces: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LeadMessageReceipt {
    pub id: String,
    pub thread_id: String,
    pub state: LeadMessageState,
    pub review: Option<LeadReviewReason>,
    pub note: String,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LeadReview {
    pub thread: LeadThreadBrief,
    pub message: LeadMessage,
    pub reason: LeadReviewReason,
}
