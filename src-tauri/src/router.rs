use crate::db::{Db, ProviderRow};
use serde_json::Value;

#[derive(Clone, Debug)]
pub struct RoutePlan {
    pub provider: ProviderRow,
    pub model: String,
    pub role: String,
    /// Fallback chain: if the primary fails with 5xx / connection error, try these.
    pub fallbacks: Vec<(ProviderRow, String)>,
}

const COMPLEX_KEYWORDS: &[&str] = &[
    "architect", "design", "refactor", "debug", "review", "spec", "plan",
    "implement", "optimize", "complex", "analyze", "system", "distributed",
];

/// Rule-based classifier: returns "architect" for complex asks, else "swarm".
pub fn classify(text: &str) -> &'static str {
    let lower = text.to_lowercase();
    if text.len() > 1200 {
        return "architect";
    }
    if COMPLEX_KEYWORDS.iter().any(|k| lower.contains(k)) {
        return "architect";
    }
    "swarm"
}

fn last_user_text(messages: &Value) -> String {
    messages
        .as_array()
        .unwrap_or(&Vec::new())
        .iter()
        .rev()
        .find(|m| m.get("role").and_then(|r| r.as_str()) == Some("user"))
        .and_then(|m| {
            let c = m.get("content")?;
            match c {
                Value::String(s) => Some(s.clone()),
                Value::Array(parts) => Some(
                    parts
                        .iter()
                        .filter_map(|p| p.get("text").and_then(|t| t.as_str()))
                        .collect::<Vec<_>>()
                        .join("\n"),
                ),
                _ => None,
            }
        })
        .unwrap_or_default()
}

impl Db {
    /// Resolve a requested model string + message history into a concrete route plan.
    ///
    /// Supported `model` forms:
    ///   - "provider!model"        -> explicit provider + slug
    ///   - role alias              -> orchestrator | architect | swarm | reviewer | image
    ///   - "auto"                  -> rule-based classify -> architect or swarm role
    ///   - bare slug               -> match against roster / provider model lists
    pub fn resolve_route(&self, requested: &str, messages: &Value) -> Option<RoutePlan> {
        let providers = self.list_providers();
        let enabled: Vec<ProviderRow> = providers.iter().filter(|p| p.enabled).cloned().collect();

        // 1) explicit provider!model
        if let Some((prov_name, slug)) = requested.split_once('!') {
            if let Some(p) = enabled.iter().find(|p| p.name == prov_name) {
                return Some(RoutePlan {
                    provider: p.clone(),
                    model: slug.to_string(),
                    role: "explicit".into(),
                    fallbacks: self.default_fallbacks(&enabled, &p.name),
                });
            }
        }

        // 2) role alias / auto
        let role = match requested {
            "auto" => classify(&last_user_text(messages)),
            "orchestrator" | "architect" | "swarm" | "reviewer" | "image" => requested,
            _ => "",
        };
        if !role.is_empty() {
            if let Some(plan) = self.route_for_role(role, &enabled) {
                return Some(plan);
            }
        }

        // 3) bare slug: openrouter slugs contain '/' or start with '~'.
        if requested.contains('/') || requested.starts_with('~') {
            if let Some(op) = enabled.iter().find(|p| p.name == "openrouter") {
                return Some(RoutePlan {
                    provider: op.clone(),
                    model: requested.to_string(),
                    role: "slug".into(),
                    fallbacks: vec![],
                });
            }
        }
        // Fall back to first enabled provider with the slug as-is.
        if let Some(p) = enabled.first() {
            return Some(RoutePlan {
                provider: p.clone(),
                model: requested.to_string(),
                role: "slug".into(),
                fallbacks: vec![],
            });
        }
        None
    }

    fn route_for_role(&self, role: &str, enabled: &[ProviderRow]) -> Option<RoutePlan> {
        let roster = self.roster_for_role(role);
        for r in roster {
            if let Some(p) = enabled.iter().find(|p| p.id == r.provider_id) {
                let fallbacks = self.default_fallbacks(enabled, &p.name);
                return Some(RoutePlan {
                    provider: p.clone(),
                    model: r.model_slug.clone(),
                    role: role.to_string(),
                    fallbacks,
                });
            }
        }
        None
    }

    /// If primary is local strata, fail over to openrouter architect/swarm models.
    /// If primary is a cloud provider, fail over to the free local strata model so a
    /// 429 throttle or 402 credit exhaustion never fails the request outright.
    fn default_fallbacks(
        &self,
        enabled: &[ProviderRow],
        primary_name: &str,
    ) -> Vec<(ProviderRow, String)> {
        let mut out = Vec::new();
        if primary_name == "strata" {
            if let Some(op) = enabled.iter().find(|p| p.name == "openrouter") {
                for r in self.roster_for_role("architect") {
                    if r.provider_id == op.id {
                        out.push((op.clone(), r.model_slug.clone()));
                        break;
                    }
                }
            }
        } else if primary_name == "openrouter" || primary_name == "venice" {
            if let Some(st) = enabled.iter().find(|p| p.name == "strata") {
                for r in self.roster_for_role("swarm") {
                    if r.provider_id == st.id {
                        out.push((st.clone(), r.model_slug.clone()));
                        break;
                    }
                }
            }
        }
        out
    }

    /// Whether an error/status should trigger failover (provider down or throttled).
    /// 429/402/529 count: a throttled or out-of-credits cloud model must hand off to the
    /// cheap local fallback instead of surfacing the error to the client.
    pub fn should_failover(status: Option<u16>, err: &str) -> bool {
        if let Some(s) = status {
            return s >= 500 || s == 503 || s == 429 || s == 402 || s == 529;
        }
        let e = err.to_lowercase();
        e.contains("connection refused")
            || e.contains("connection")
            || e.contains("timed out")
            || e.contains("tcp")
            || e.contains("dns")
            || e.contains("strata:")
    }
}

// ---------------------------------------------------------------------------
// Step 7 algorithms: EWMA latency anomaly + LinUCB contextual bandit
// ---------------------------------------------------------------------------

/// EWMA-style latency stats over the most recent usage rows for a
/// provider+model pair (mean / std-dev / latest, straight from usage_logs).
#[derive(Debug, Clone, Copy)]
pub struct LatencyStats {
    pub n: usize,
    pub mean: f64,
    pub sd: f64,
    pub latest: f64,
}

pub fn latency_stats(db: &Db, provider: &str, model: &str, window: usize) -> LatencyStats {
    let rows = db.recent_usage((window * 4).max(16) as i64);
    let lats: Vec<f64> = rows
        .iter()
        .filter(|r| r.provider == provider && r.model == model)
        .take(window)
        .map(|r| r.latency_ms as f64)
        .collect();
    let latest = lats.first().copied().unwrap_or(0.0);
    let n = lats.len();
    let mean = if n > 0 {
        lats.iter().sum::<f64>() / n as f64
    } else {
        0.0
    };
    let var = if n > 1 {
        lats.iter().map(|x| (x - mean).powi(2)).sum::<f64>() / (n - 1) as f64
    } else {
        0.0
    };
    LatencyStats {
        n,
        mean,
        sd: var.sqrt(),
        latest,
    }
}

/// Preemptive failover predicate: latest latency > mean + 3 * std_dev.
pub fn latency_anomaly(db: &Db, provider: &str, model: &str) -> bool {
    let s = latency_stats(db, provider, model, 20);
    s.n >= 5 && s.latest > s.mean + 3.0 * s.sd
}

/// LinUCB contextual bandit: 4 task features, 2 arms (0 = local strata,
/// 1 = cloud openrouter). State persists in SQLite settings (`linucb_state`).
pub const LUCB_D: usize = 4;
pub const LUCB_ARMS: usize = 2;
pub const LUCB_ALPHA: f64 = 1.0;

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct LinUcbState {
    /// arm-major row-major A matrices (arms * d * d), identity-initialized.
    pub a: Vec<f64>,
    /// arm-major b vectors (arms * d).
    pub b: Vec<f64>,
    pub pulls: Vec<usize>,
}

impl LinUcbState {
    pub fn new() -> Self {
        let mut a = vec![0.0f64; LUCB_ARMS * LUCB_D * LUCB_D];
        for arm in 0..LUCB_ARMS {
            for i in 0..LUCB_D {
                a[arm * LUCB_D * LUCB_D + i * LUCB_D + i] = 1.0;
            }
        }
        Self {
            a,
            b: vec![0.0; LUCB_ARMS * LUCB_D],
            pulls: vec![0; LUCB_ARMS],
        }
    }

    pub fn load(db: &Db) -> Self {
        db.get_setting("linucb_state")
            .and_then(|s| serde_json::from_str::<Self>(&s).ok())
            .filter(|s| {
                s.a.len() == LUCB_ARMS * LUCB_D * LUCB_D && s.b.len() == LUCB_ARMS * LUCB_D
            })
            .unwrap_or_else(Self::new)
    }

    pub fn save(&self, db: &Db) {
        if let Ok(s) = serde_json::to_string(self) {
            db.set_setting("linucb_state", &s);
        }
    }

    /// Invert the arm's 4x4 A matrix (Gauss-Jordan).
    fn ainv(&self, arm: usize) -> [[f64; 4]; 4] {
        let mut m = [[0.0f64; 8]; 4];
        for i in 0..4 {
            for j in 0..4 {
                m[i][j] = self.a[arm * 16 + i * 4 + j];
            }
            m[i][4 + i] = 1.0;
        }
        for col in 0..4 {
            let mut piv = col;
            for r in col + 1..4 {
                if m[r][col].abs() > m[piv][col].abs() {
                    piv = r;
                }
            }
            m.swap(col, piv);
            let p = m[col][col];
            if p.abs() < 1e-9 {
                continue;
            }
            for j in 0..8 {
                m[col][j] /= p;
            }
            for r in 0..4 {
                if r == col {
                    continue;
                }
                let f = m[r][col];
                if f != 0.0 {
                    for j in 0..8 {
                        m[r][j] -= f * m[col][j];
                    }
                }
            }
        }
        let mut out = [[0.0f64; 4]; 4];
        for i in 0..4 {
            for j in 0..4 {
                out[i][j] = m[i][4 + j];
            }
        }
        out
    }

    /// UCB score: x·(A⁻¹b) + alpha·sqrt(x·A⁻¹·x).
    pub fn arm_score(&self, arm: usize, x: &[f64; 4]) -> f64 {
        let ainv = self.ainv(arm);
        let mut theta = [0.0f64; 4];
        for i in 0..4 {
            let mut s = 0.0;
            for j in 0..4 {
                s += ainv[i][j] * self.b[arm * 4 + j];
            }
            theta[i] = s;
        }
        let mut xtheta = 0.0;
        let mut var = 0.0;
        for i in 0..4 {
            xtheta += x[i] * theta[i];
            let mut s = 0.0;
            for j in 0..4 {
                s += ainv[i][j] * x[j];
            }
            var += x[i] * s;
        }
        xtheta + LUCB_ALPHA * var.max(0.0).sqrt()
    }

    pub fn choose(&self, x: &[f64; 4]) -> usize {
        // Strict > keeps the LOCAL arm on ties (max_by would return the last max).
        let mut best = 0usize;
        let mut best_score = self.arm_score(0, x);
        for arm in 1..LUCB_ARMS {
            let s = self.arm_score(arm, x);
            if s > best_score {
                best = arm;
                best_score = s;
            }
        }
        best
    }

    pub fn update(&mut self, arm: usize, x: &[f64; 4], reward: f64) {
        for i in 0..4 {
            for j in 0..4 {
                self.a[arm * 16 + i * 4 + j] += x[i] * x[j];
            }
            self.b[arm * 4 + i] += reward * x[i];
        }
        if arm < self.pulls.len() {
            self.pulls[arm] += 1;
        }
    }
}

/// Task features: [token_count_norm, code_density, file_fanout, is_review_retry].
pub fn task_features(text: &str) -> [f64; 4] {
    let len = text.len().max(1) as f64;
    let token_norm = (crate::optimize::estimate_tokens(text) as f64 / 4000.0).clamp(0.0, 1.0);
    let code_marks = text.matches(['`', '{', '}', '(', ')', '=', ';']).count() as f64 / len;
    let code_density = (code_marks * 8.0).clamp(0.0, 1.0);
    let fanout = text
        .split_whitespace()
        .filter(|w| w.contains('.') && w.len() > 4)
        .count() as f64
        / 8.0;
    let file_fanout = fanout.clamp(0.0, 1.0);
    let is_review = if text.to_lowercase().contains("review") {
        1.0
    } else {
        0.0
    };
    [token_norm, code_density, file_fanout, is_review]
}

/// Bandit-driven route for plain "auto" requests. Returns None when the roster
/// cannot serve either arm (caller falls back to deterministic routing).
pub fn auto_plan(db: &Db, text: &str) -> Option<RoutePlan> {
    let providers = db.list_providers();
    let enabled: Vec<ProviderRow> = providers.iter().filter(|p| p.enabled).cloned().collect();
    let local = enabled.iter().find(|p| p.name == "strata")?;
    let cloud = enabled.iter().find(|p| p.name == "openrouter")?;
    let arm = LinUcbState::load(db).choose(&task_features(text));
    let (provider, slug, role) = if arm == 1 {
        let slug = db
            .roster_for_role("architect")
            .iter()
            .find(|r| r.provider_id == cloud.id)
            .map(|r| r.model_slug.clone())
            .or_else(|| {
                db.roster_for_role("swarm")
                    .iter()
                    .find(|r| r.provider_id == cloud.id)
                    .map(|r| r.model_slug.clone())
            })?;
        (cloud.clone(), slug, "architect")
    } else {
        let slug = db
            .roster_for_role("swarm")
            .iter()
            .find(|r| r.provider_id == local.id)
            .map(|r| r.model_slug.clone())
            .or_else(|| {
                db.roster_for_role("architect")
                    .iter()
                    .find(|r| r.provider_id == local.id)
                    .map(|r| r.model_slug.clone())
            })?;
        (local.clone(), slug, "swarm")
    };
    let fallbacks = db.default_fallbacks(&enabled, &provider.name);
    Some(RoutePlan {
        provider,
        model: slug,
        role: role.to_string(),
        fallbacks,
    })
}
