use crate::contract::support::Support;

pub static SUPPORT: Support = Support {
    lead: super::lead::lead_support(),
    limits: super::limits::limit_support,
    hooks: super::hooks::HOOKS,
};
