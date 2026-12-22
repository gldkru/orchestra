//! Policy knobs. Everything an environment tunes lives here; the reducer has
//! no hard-coded tool names, models, hosts or paths.

use crate::model::Tier;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    #[serde(default)]
    pub engine: EngineConfig,
    pub pools: Vec<PoolConfig>,
    pub profiles: Vec<ProfileConfig>,
    #[serde(default)]
    pub providers: Vec<ProviderConfig>,
    pub routing: RoutingConfig,
    #[serde(default)]
    pub review: ReviewConfig,
    #[serde(default)]
    pub lanes: Vec<LaneConfig>,
    #[serde(default)]
    pub brief: BriefConfig,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct EngineConfig {
    /// Highest first. Default priority is the second to last entry.
    pub priorities: Vec<String>,
    pub base_ref: String,
    pub branch_prefix: String,
    /// Silence before a nudge, and again before the session is declared lost.
    pub stall_secs: u64,
    /// Worker attempts (initial + restarts) before escalation.
    pub max_attempts: u32,
    /// Review returns before escalation.
    pub max_returns: u32,
    /// Merge-queue rejections before escalation.
    pub max_rejections: u32,
    /// Reviewer restarts before escalation.
    pub max_review_attempts: u32,
    /// Refused done reports before escalation.
    pub max_report_fixes: u32,
    /// Escalate when diff exceeds `budget_lines * budget_overrun_pct / 100`.
    pub budget_overrun_pct: u32,
    /// Cost of a task between two decisions, unless it sets its own; 0 = no
    /// limit.
    pub budget_cents: u32,
    /// Idle sessions older than this may be stopped to admit queued work.
    pub park_idle_after_secs: u64,
    /// Merge-queue silence that raises a decision.
    pub queue_silent_secs: u64,
    /// Stop the worker session once its branch is in the merge queue.
    pub stop_worker_on_enqueue: bool,
    /// Tiers that must attach evidence (scenario runs, screenshots).
    pub evidence_tiers: Vec<Tier>,
}

impl Default for EngineConfig {
    fn default() -> Self {
        Self {
            priorities: ["p0", "fast", "p1", "p2", "p3"].map(String::from).to_vec(),
            base_ref: "main".into(),
            branch_prefix: "task/".into(),
            stall_secs: 1800,
            max_attempts: 3,
            max_returns: 2,
            max_rejections: 3,
            max_review_attempts: 2,
            max_report_fixes: 2,
            budget_overrun_pct: 150,
            budget_cents: 0,
            park_idle_after_secs: 1200,
            queue_silent_secs: 7200,
            stop_worker_on_enqueue: true,
            evidence_tiers: vec![Tier::M, Tier::L],
        }
    }
}

/// A capacity domain (host, machine, account). Idle sessions count toward
/// `max_sessions`: they hold RAM. Only active ones count toward `max_active`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PoolConfig {
    pub name: String,
    pub max_sessions: u32,
    pub max_active: u32,
    /// What hosts in this pool offer; matched against `TaskSpec::requires`.
    #[serde(default)]
    pub capabilities: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProfileConfig {
    pub name: String,
    pub pool: String,
    #[serde(default)]
    pub provider: String,
    /// Profile used for the next attempt after a lost session.
    #[serde(default)]
    pub escalate_to: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProviderConfig {
    pub name: String,
    pub max_active: u32,
}

/// First matching rule wins; empty fields match anything.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RoutingConfig {
    pub default: String,
    #[serde(default)]
    pub rules: Vec<RouteRule>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RouteRule {
    #[serde(default)]
    pub tier: Option<Tier>,
    #[serde(default)]
    pub kind: Option<String>,
    pub profile: String,
}

/// Reviewer profile per tier; `None` means the tier needs no review.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReviewConfig {
    #[serde(default, rename = "S")]
    pub s: Option<String>,
    #[serde(default, rename = "M")]
    pub m: Option<String>,
    #[serde(default, rename = "L")]
    pub l: Option<String>,
}

impl ReviewConfig {
    pub fn profile(&self, tier: Tier) -> Option<&str> {
        match tier {
            Tier::S => self.s.as_deref(),
            Tier::M => self.m.as_deref(),
            Tier::L => self.l.as_deref(),
        }
    }
}

/// A serialized resource: at most `max_enqueued` of its tasks in the merge
/// queue, ordinals assigned in landing order starting at `next`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LaneConfig {
    pub name: String,
    #[serde(default = "one")]
    pub max_enqueued: u32,
    /// First free ordinal; `None` = lane without ordinals.
    #[serde(default)]
    pub next: Option<u32>,
}

fn one() -> u32 {
    1
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BriefConfig {
    /// Prepended to every worker brief.
    #[serde(default)]
    pub include: Vec<String>,
    /// Added for workers in the named pool.
    #[serde(default)]
    pub pool_include: Vec<PoolInclude>,
    /// Prepended to every reviewer brief.
    #[serde(default)]
    pub review_include: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PoolInclude {
    pub pool: String,
    pub files: Vec<String>,
}

impl Config {
    pub fn profile(&self, name: &str) -> Option<&ProfileConfig> {
        self.profiles.iter().find(|p| p.name == name)
    }

    pub fn pool(&self, name: &str) -> Option<&PoolConfig> {
        self.pools.iter().find(|p| p.name == name)
    }

    pub fn provider_cap(&self, name: &str) -> Option<u32> {
        self.providers.iter().find(|p| p.name == name).map(|p| p.max_active)
    }

    pub fn lane(&self, name: &str) -> Option<&LaneConfig> {
        self.lanes.iter().find(|l| l.name == name)
    }

    /// The profile's pool offers every capability in `requires`.
    pub fn capable(&self, profile: &str, requires: &[String]) -> bool {
        let caps = self.profile(profile).and_then(|p| self.pool(&p.pool)).map_or(&[][..], |p| &p.capabilities[..]);
        requires.iter().all(|r| caps.contains(r))
    }

    pub fn rank(&self, priority: &str) -> Option<u8> {
        self.engine.priorities.iter().position(|p| p == priority).map(|i| i as u8)
    }

    pub fn default_priority(&self) -> &str {
        let p = &self.engine.priorities;
        &p[p.len().saturating_sub(2)]
    }

    pub fn route(&self, tier: Tier, kind: &str) -> &str {
        self.routing
            .rules
            .iter()
            .find(|r| r.tier.is_none_or(|t| t == tier) && r.kind.as_deref().is_none_or(|k| k == kind))
            .map_or(self.routing.default.as_str(), |r| r.profile.as_str())
    }

    /// Cross-reference check; run once at load (system boundary).
    pub fn validate(&self) -> Result<(), String> {
        if self.engine.priorities.is_empty() {
            return Err("engine.priorities is empty".into());
        }
        for p in &self.profiles {
            if self.pool(&p.pool).is_none() {
                return Err(format!("profile {}: unknown pool {}", p.name, p.pool));
            }
            if let Some(e) = &p.escalate_to
                && self.profile(e).is_none()
            {
                return Err(format!("profile {}: unknown escalate_to {e}", p.name));
            }
        }
        let referenced = std::iter::once(self.routing.default.as_str())
            .chain(self.routing.rules.iter().map(|r| r.profile.as_str()))
            .chain([&self.review.s, &self.review.m, &self.review.l].into_iter().flatten().map(String::as_str));
        for name in referenced {
            if self.profile(name).is_none() {
                return Err(format!("unknown profile {name}"));
            }
        }
        for pool in &self.pools {
            if pool.max_active == 0 || pool.max_active > pool.max_sessions {
                return Err(format!("pool {}: need 0 < max_active <= max_sessions", pool.name));
            }
        }
        for lane in &self.lanes {
            // Ordinals are assigned in landing order; with two branches in
            // the queue, landing order is not enqueue order.
            if lane.max_enqueued == 0 || (lane.next.is_some() && lane.max_enqueued != 1) {
                return Err(format!("lane {}: need max_enqueued >= 1, and = 1 with ordinals", lane.name));
            }
        }
        Ok(())
    }
}
