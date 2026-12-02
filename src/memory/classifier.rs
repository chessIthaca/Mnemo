// Copyright (c) 2026 Carsten Hess
// SPDX-License-Identifier: MIT
// See LICENSE in the repository root.

//! The optional Laya classifier — fast, calibrated "System 1" decisions.
//!
//! [`Classifier`] answers typed questions (`choice` / `score` / `noul`)
//! about a state text. The only configured backend is a `laya-serve`
//! instance reached over HTTP (`POST /v1/systemone` — Laya's Jev-compatible
//! wire protocol); in managed mode the app itself downloads and runs that
//! instance as a sidecar (the `ipc::laya` runtime module in the app crate),
//! while external mode points at a user-run instance. The classifier is
//! **opt-in and disabled by default**:
//! with Laya off (or enabled without an endpoint) `build_classifier` returns
//! `None` and the runtime slot stays empty — no backend object exists at all,
//! so there are zero calls, zero cost, and zero new failure modes.
//! [`NoClassifier`] remains available as an explicit no-op (tests, or a
//! caller that wants a total `Classifier` with no endpoint).
//!
//! Like the [`Embedder`](super::Embedder) contract, [`Classifier::classify`]
//! is infallible by design: a disabled backend, an unreachable endpoint, or a
//! malformed response yields `None` (no answer) rather than an error, so
//! callers keep their pre-classifier behavior. Answers are confidence-gated
//! by the caller (see [`Answer::confidence`]) — the shipped checkpoints are
//! near-chance zero-shot on custom tasks and over-confident until a
//! per-(question type, option count) temperature refit on held-out data, so
//! no decision may gate on an unvalidated probability.

use std::collections::BTreeMap;
use std::sync::{Arc, RwLock};
use std::time::Duration;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};

/// A typed question for the classifier — one of Laya's three decision
/// primitives. Serializes to one `questions` entry of the `/v1/systemone`
/// payload (e.g. `{"type":"choice","instructions":"…","criteria":{…}}`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum Question {
    /// Pick one label. `criteria` maps each option label → the description
    /// the model reads. Labels are rendered verbatim — avoid boolean-ish
    /// labels (`true` / `yes`), which the checkpoints can follow instead of
    /// the descriptions.
    Choice {
        /// The question shown to the model.
        instructions: String,
        /// Option label → description, rendered verbatim.
        criteria: BTreeMap<String, String>,
    },
    /// Pick an ordinal level. `criteria` lists the rubric levels from lowest
    /// to highest; the answer is the expected level on that scale.
    Score {
        /// The question shown to the model.
        instructions: String,
        /// Rubric levels, lowest → highest.
        criteria: Vec<String>,
    },
    /// A yes/no probability (Laya's `noul` primitive): the answer is the
    /// calibrated `P(true)` in 0.0–1.0.
    NoUl {
        /// The question shown to the model.
        instructions: String,
        /// Optional overrides for the model-facing option text. When present,
        /// Laya requires exactly the keys `true` and `false`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        criteria: Option<BTreeMap<String, String>>,
    },
}

/// A classifier's answer to one [`Question`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum Answer {
    /// A choice answer: the top label + the calibrated confidence of that
    /// pick; `probabilities` carries the per-option distribution when the
    /// backend reports one (empty otherwise).
    Choice {
        /// The chosen label (one of the question's criterion keys).
        label: String,
        /// Calibrated confidence of the pick (0.0–1.0).
        confidence: f64,
        /// Per-option probabilities, when reported.
        probabilities: BTreeMap<String, f64>,
    },
    /// A score answer: the expected level on the rubric scale + confidence.
    Score {
        /// The expected level (fractional, within the rubric's range).
        value: f64,
        /// Calibrated confidence of the answer (0.0–1.0).
        confidence: f64,
    },
    /// A yes/no answer: the calibrated probability of "true" (0.0–1.0).
    NoUl {
        /// P(true), 0.0–1.0.
        probability: f64,
    },
}

impl Answer {
    /// The calibrated confidence of the answer (0.0–1.0) — a choice/score
    /// carries an explicit confidence; a noul's `P(true)` is its confidence
    /// (Laya's own gating example gates on exactly this number). Callers
    /// apply their own threshold: below it, fall back to the pre-classifier
    /// behavior.
    pub fn confidence(&self) -> f64 {
        match self {
            Answer::Choice { confidence, .. } => *confidence,
            Answer::Score { confidence, .. } => *confidence,
            Answer::NoUl { probability } => *probability,
        }
    }
}

/// The live status of the classifier, surfaced to the UI. Off by default —
/// with Laya disabled (or unconfigured) the app behaves exactly as before.
///
/// The managed-runtime lifecycle adds three transient states (the embedding
/// models' honesty contract: never show "ready" before it is):
/// `Installing` / `Downloading` while the Settings → Classifier setup
/// pipeline fetches the uv binary, builds the venv, and pulls the
/// checkpoint; `Starting` between spawning the local `laya-serve` sidecar
/// and its first successful answer. A terminal `Ready` / `Failed` always
/// follows.
///
/// Serialization is externally tagged (the default): unit variants serialize
/// as bare lowercase strings (`"disabled"`, …) matching the frontend string
/// comparisons (the [`EmbedderStatus`](super::EmbedderStatus) convention);
/// `Downloading` serializes as `{"downloading": {"label": …, "progress": …}}`
/// exactly like [`EmbedderStatus::Downloading`], and `FineTuning` as
/// `{"finetuning": {"label": …}}`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
#[serde(rename_all = "lowercase")]
pub enum ClassifierStatus {
    /// Laya is off (the default) or enabled without an endpoint; no
    /// classifier call is ever attempted and no backend object exists.
    #[default]
    Disabled,
    /// Enabled with an endpoint; calls are attempted.
    Ready,
    /// The last call failed (unreachable endpoint, malformed response).
    /// Calls keep being attempted — a success flips back to `Ready` — while
    /// callers fall back on the `None` answer.
    Failed,
    /// The managed runtime is installing (Python env / `laya[serve]`
    /// packages) — no download progress yet. Set only by the setup pipeline.
    Installing,
    /// A managed-runtime asset is downloading. `label` names the asset
    /// (`"uv"`, `"runtime"`, the checkpoint id); `progress` is a
    /// best-effort 0.0–1.0.
    Downloading {
        /// Human-facing asset name.
        label: String,
        /// Best-effort fraction downloaded (0.0–1.0).
        progress: f64,
    },
    /// The managed `laya-serve` sidecar has been spawned on `127.0.0.1` but
    /// has not answered the readiness probe yet — `Ready` (probe ok) or
    /// `Failed` (timeout/crash) follows.
    Starting,
    /// The startup failure-triage fine-tune is running in the background
    /// (managed mode): the sidecar keeps serving the current checkpoint. On
    /// success the server restarts against the fine-tuned artifact
    /// (`Starting` → `Ready`); on any skip the status returns to `Ready` —
    /// only a still-own `FineTuning` is ever overwritten by the restore.
    FineTuning {
        /// Human-facing description (the checkpoint id being fine-tuned).
        label: String,
    },
}

/// A classifier answers typed [`Question`]s about a state text with
/// calibrated probabilities.
///
/// Infallible by design, mirroring [`Embedder`](super::Embedder): `None`
/// means "no answer" — disabled, unreachable, or unparseable — and the
/// caller falls back to its pre-classifier behavior. A `Some` answer is only
/// as trustworthy as its [`Answer::confidence`]; gate on the caller's own
/// threshold, never on the mere presence of an answer.
#[async_trait]
pub trait Classifier: Send + Sync {
    /// Answer one [`Question`] about `state` (the text the question decides
    /// about — a prompt, a tool output, a memory's content). `None` = no
    /// answer. Never fails: a disabled or broken backend returns `None`.
    async fn classify(&self, state: &str, question: &Question) -> Option<Answer>;

    /// Answer several [`Question`]s about ONE `state` in a single backend
    /// request. `questions` pairs a wire key — the `questions` map entry the
    /// backend keys its answer by — with the question asked under it; the
    /// returned vector is positional, one slot per question, `None` for a
    /// question the backend did not answer.
    ///
    /// The default implementation loops [`classify`](Self::classify), so every
    /// backend that cannot batch stays correct unchanged; [`LayaClassifier`]
    /// overrides it with ONE `/v1/systemone` request, which is what makes a
    /// compound (multi-question) decision cost a single round-trip.
    async fn classify_many(
        &self,
        state: &str,
        questions: &[(&str, Question)],
    ) -> Vec<Option<Answer>> {
        let mut answers = Vec::with_capacity(questions.len());
        for (_, question) in questions {
            answers.push(self.classify(state, question).await);
        }
        answers
    }
}

/// The shared, swappable classifier slot (D5): the hot-reload handle every
/// owner that can replace a live classifier mid-run holds — the factory's
/// free slot, the Laya setup arms, the GUI's `laya_setup`. The outer
/// `Option` each site carries on top means "no slot at all" (Laya
/// disabled), distinct from a slot that is present but empty.
pub type ClassifierSlot =
    std::sync::Arc<std::sync::RwLock<Option<std::sync::Arc<dyn Classifier>>>>;

/// The no-op classifier: never answers, never calls anything — an explicit
/// total [`Classifier`] for callers that want one (tests, or a default in
/// place of `Option`). This is NOT what the app builds while Laya is off:
/// disabled means no backend at all — `build_classifier` returns `None`,
/// which is the strictest form of "behaves exactly as before".
pub struct NoClassifier;

impl NoClassifier {
    /// Create the no-op classifier.
    pub fn new() -> Self {
        Self
    }
}

impl Default for NoClassifier {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl Classifier for NoClassifier {
    async fn classify(&self, _state: &str, _question: &Question) -> Option<Answer> {
        None
    }
}

/// How long one classifier call may take before it is abandoned. Laya answers
/// a warm checkpoint in tens of milliseconds; the generous bound also covers a
/// cold CPU-side checkpoint load, while a wedged endpoint can never hang a
/// caller indefinitely. A timeout is a `None` answer + `Failed` status, like
/// every other failure.
pub const LAYA_REQUEST_TIMEOUT: Duration = Duration::from_secs(10);

/// The Jev-compatible route `laya-serve` serves.
const LAYA_SYSTEMONE_PATH: &str = "/v1/systemone";

/// The single `questions` key every request uses: `laya-serve` keys its
/// `answers` by the question name the client sent, so one fixed name keeps the
/// request/response mapping inside this file.
const LAYA_QUESTION_KEY: &str = "question";

/// The Laya backend: `POST {endpoint}/v1/systemone`, Laya's Jev-compatible
/// wire protocol (see the module docs).
///
/// Failure-protected per the [`Classifier`] contract: a connection error, a
/// timeout, a non-success status, or an unparseable body all yield `None` and
/// flip the shared status to [`ClassifierStatus::Failed`] — no retries, no
/// panics, and no startup probe (constructing the client does no I/O). A
/// successful round-trip flips the status back to `Ready`.
pub struct LayaClassifier {
    /// One client per classifier, so connections are pooled across calls.
    client: reqwest::Client,
    /// Normalized `laya-serve` base URL (no trailing '/').
    endpoint: String,
    /// The shared status the IPC layer surfaces to Settings.
    status: Arc<RwLock<ClassifierStatus>>,
    /// The bearer key for a hosted Jev-compatible endpoint, if any. `None`
    /// sends no `Authorization` header at all, which is what a local
    /// `laya-serve` expects. Held privately on purpose: never printed, logged
    /// or copied into an error message.
    api_key: Option<String>,
    /// The top-level `model` string a hosted Jev requires (it answers 422
    /// without one). `None` leaves the request body untouched, which is what
    /// a local `laya-serve` expects.
    model: Option<String>,
}

impl LayaClassifier {
    /// Build a Laya backend for `endpoint` — the `laya-serve` base URL, e.g.
    /// `http://127.0.0.1:8000` — with [`LAYA_REQUEST_TIMEOUT`] as the
    /// per-request bound.
    ///
    /// Fails only when the HTTP client itself cannot be built (for
    /// reqwest+rustls this essentially cannot happen); the caller
    /// (`build_classifier`) treats a failure as "no classifier", so the app
    /// keeps its pre-classifier behavior either way.
    pub fn new(
        endpoint: impl Into<String>,
        status: Arc<RwLock<ClassifierStatus>>,
    ) -> Result<Self, reqwest::Error> {
        Self::with_timeout(endpoint, status, LAYA_REQUEST_TIMEOUT)
    }

    /// Build a Laya backend with an explicit per-request timeout (the tests
    /// use a short one to exercise the timeout path).
    pub fn with_timeout(
        endpoint: impl Into<String>,
        status: Arc<RwLock<ClassifierStatus>>,
        timeout: Duration,
    ) -> Result<Self, reqwest::Error> {
        let client = reqwest::Client::builder().timeout(timeout).build()?;
        Ok(Self {
            client,
            endpoint: endpoint.into().trim().trim_end_matches('/').to_string(),
            status,
            api_key: None,
            model: None,
        })
    }

    /// Attach the optional bearer API key a hosted Jev-compatible endpoint
    /// (TypeSafe's Jev) requires on its `/v1/systemone` route.
    ///
    /// A blank key — empty or whitespace only — becomes `None`, so a caller can
    /// pass an unset environment variable straight through. A local
    /// `laya-serve` needs no key: with `None` the request carries no
    /// `Authorization` header, exactly as before this method existed. The key
    /// stays private to the client and is never logged or reported.
    pub fn with_api_key(mut self, key: Option<String>) -> Self {
        self.api_key = key
            .map(|key| key.trim().to_string())
            .filter(|key| !key.is_empty());
        self
    }

    /// Send `model` as the top-level `"model"` field (hosted Jev requires
    /// it). A blank name becomes `None`: the body is then unchanged.
    pub fn with_model(mut self, model: Option<String>) -> Self {
        self.model = model
            .map(|model| model.trim().to_string())
            .filter(|model| !model.is_empty());
        self
    }

    /// The `/v1/systemone` request body for several typed questions about ONE
    /// `state`: `{"state": <text>, "questions": {<key>: <typed question>, …}}`
    /// — the compound form, where each question carries its own key and the
    /// backend keys its answers by the same names.
    ///
    /// This and `parse_answer_for` are the complete Laya wire mapping, kept
    /// together so a protocol correction is a one-place change. `None` means a
    /// question could not be serialized — impossible for the current
    /// [`Question`] shape (strings, numbers and maps only) — handled rather
    /// than panicked on, per the failure-protected contract.
    fn systemone_request_many(
        state: &str,
        questions: &[(&str, &Question)],
    ) -> Option<serde_json::Value> {
        let mut map = serde_json::Map::new();
        for (key, question) in questions {
            map.insert((*key).to_string(), serde_json::to_value(question).ok()?);
        }
        Some(serde_json::json!({ "state": state, "questions": map }))
    }

    /// The single-question form of [`Self::systemone_request_many`]: the pinned
    /// wire shape `{"state": <text>, "questions": {"question": …}}`
    /// (see [`LAYA_QUESTION_KEY`]).
    fn systemone_request(state: &str, question: &Question) -> Option<serde_json::Value> {
        Self::systemone_request_many(state, &[(LAYA_QUESTION_KEY, question)])
    }

    /// Parse a `/v1/systemone` response body into the answer for the question
    /// sent under `key`.
    ///
    /// The Jev-compatible answer shape is
    /// `{"answers": {"<key>": {"choice": "billing", "confidence": 0.94,
    /// "probabilities": {"billing": 0.94, "other": 0.06}}}}`; `score` and
    /// `noul` entries carry their primitive's value the same way, and the
    /// `{input_tokens, output_tokens}` usage block is ignored. A missing
    /// answer for `key`, or a mismatched primitive, is `None` (the
    /// failure-protected path). A missing `confidence` reads as `0.0`:
    /// callers gate on it, so an unreported confidence is never trusted.
    fn parse_answer_for(
        key: &str,
        question: &Question,
        body: &serde_json::Value,
    ) -> Option<Answer> {
        let entry = body.get("answers")?.get(key)?;
        let confidence = entry
            .get("confidence")
            .and_then(|v| v.as_f64())
            .unwrap_or(0.0);
        match question {
            Question::Choice { .. } => {
                let label = entry.get("choice")?.as_str()?.to_string();
                let probabilities = entry
                    .get("probabilities")
                    .and_then(|v| v.as_object())
                    .map(|map| {
                        map.iter()
                            .filter_map(|(k, v)| v.as_f64().map(|p| (k.clone(), p)))
                            .collect::<BTreeMap<String, f64>>()
                    })
                    .unwrap_or_default();
                Some(Answer::Choice {
                    label,
                    confidence,
                    probabilities,
                })
            }
            Question::Score { .. } => Some(Answer::Score {
                value: entry.get("score")?.as_f64()?,
                confidence,
            }),
            Question::NoUl { .. } => Some(Answer::NoUl {
                probability: entry.get("noul")?.as_f64()?,
            }),
        }
    }

    /// The single-question form of [`Self::parse_answer_for`]: the answer for
    /// the pinned [`LAYA_QUESTION_KEY`] entry.
    fn parse_answer(question: &Question, body: &serde_json::Value) -> Option<Answer> {
        Self::parse_answer_for(LAYA_QUESTION_KEY, question, body)
    }

    /// POST `body` to `/v1/systemone` and return the parsed response payload —
    /// `None` for every transport and protocol failure (connection error,
    /// timeout, non-success status, unparseable body), the failure-protected
    /// contract the [`Classifier`] trait promises its callers.
    async fn post_systemone(&self, body: &serde_json::Value) -> Option<serde_json::Value> {
        let response = self.systemone_request_builder(body).send().await.ok()?;
        if !response.status().is_success() {
            return None;
        }
        response.json().await.ok()
    }

    /// The `/v1/systemone` POST for `body`, with the bearer header only when a
    /// key is configured — so the request to a local `laya-serve` stays
    /// byte-for-byte what it was.
    fn systemone_request_builder(&self, body: &serde_json::Value) -> reqwest::RequestBuilder {
        let url = format!("{}{}", self.endpoint, LAYA_SYSTEMONE_PATH);
        let request = match (&self.model, body.as_object()) {
            (Some(model), Some(map)) => {
                let mut map = map.clone();
                map.insert("model".into(), serde_json::Value::String(model.clone()));
                self.client.post(&url).json(&map)
            }
            _ => self.client.post(&url).json(body),
        };
        match &self.api_key {
            Some(key) => request.bearer_auth(key),
            None => request,
        }
    }

    /// The connection test Settings runs against a (hosted) Jev-compatible
    /// service: ONE small `choice` question through the same request
    /// [`Classifier::classify`] sends, but keeping WHY it failed —
    /// [`post_systemone`](Self::post_systemone)'s `None` loses the status.
    ///
    /// `Ok(())` once an answer parsed. The error is a short reason —
    /// `"401 Unauthorized"` (the HTTP status), `"timed out"`,
    /// `"connection failed"` or `"no answer in the response"` — built only
    /// from the status and fixed text, so it never carries the key. Leaves
    /// the shared status untouched.
    pub async fn probe(&self) -> Result<(), String> {
        let question = Question::Choice {
            instructions: "Which kind of message is this?".into(),
            criteria: BTreeMap::from([
                ("check".to_string(), "a connection check".to_string()),
                ("other".to_string(), "anything else".to_string()),
            ]),
        };
        let body = Self::systemone_request("Mnemo connection check", &question)
            .ok_or_else(|| "the test question could not be built".to_string())?;
        let response = self
            .systemone_request_builder(&body)
            .send()
            .await
            .map_err(|err| {
                if err.is_timeout() {
                    "timed out".to_string()
                } else {
                    "connection failed".to_string()
                }
            })?;
        let status = response.status();
        if !status.is_success() {
            return Err(status.to_string());
        }
        let no_answer = || "no answer in the response".to_string();
        let payload: serde_json::Value = response.json().await.map_err(|_| no_answer())?;
        Self::parse_answer(&question, &payload)
            .map(|_| ())
            .ok_or_else(no_answer)
    }

    /// Flip the shared status. A poisoned lock means another thread panicked
    /// mid-write, so propagating the panic is the honest response.
    fn set_status(&self, status: ClassifierStatus) {
        *self.status.write().expect("classifier status lock poisoned") = status;
    }
}

#[async_trait]
impl Classifier for LayaClassifier {
    async fn classify(&self, state: &str, question: &Question) -> Option<Answer> {
        let body = match Self::systemone_request(state, question) {
            Some(body) => body,
            None => {
                self.set_status(ClassifierStatus::Failed);
                return None;
            }
        };
        // Every transport or protocol failure is the same outcome: `None`.
        let answer = self
            .post_systemone(&body)
            .await
            .and_then(|payload| Self::parse_answer(question, &payload));
        self.set_status(if answer.is_some() {
            ClassifierStatus::Ready
        } else {
            ClassifierStatus::Failed
        });
        answer
    }

    /// ONE `/v1/systemone` POST for every question, then each answer parsed
    /// under the key its question was sent with.
    ///
    /// Status: `Ready` only when EVERY asked question was answered — for a
    /// one-question ask that is exactly the single-question contract (a
    /// parsed answer is `Ready`) — and `Failed` otherwise, including a request
    /// that could not be built, a connection error, a timeout, a non-success
    /// status and an unparseable body. A question the backend left out keeps
    /// its `None` slot while its siblings still answer, so a partial response
    /// costs one caller-side fallback instead of the whole decision.
    async fn classify_many(
        &self,
        state: &str,
        questions: &[(&str, Question)],
    ) -> Vec<Option<Answer>> {
        let ask: Vec<(&str, &Question)> = questions.iter().map(|(key, q)| (*key, q)).collect();
        let Some(body) = Self::systemone_request_many(state, &ask) else {
            self.set_status(ClassifierStatus::Failed);
            return vec![None; questions.len()];
        };
        let answers = match self.post_systemone(&body).await {
            Some(payload) => questions
                .iter()
                .map(|(key, question)| Self::parse_answer_for(key, question, &payload))
                .collect::<Vec<_>>(),
            None => vec![None; questions.len()],
        };
        // An empty ask has nothing to trust: no question, no `Ready`.
        let all_answered = !answers.is_empty() && answers.iter().all(Option::is_some);
        self.set_status(if all_answered {
            ClassifierStatus::Ready
        } else {
            ClassifierStatus::Failed
        });
        answers
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn billing_choice() -> Question {
        Question::Choice {
            instructions: "Which department should handle this?".into(),
            criteria: BTreeMap::from([
                (
                    "billing".to_string(),
                    "invoices, payments, refunds".to_string(),
                ),
                ("other".to_string(), "everything else".to_string()),
            ]),
        }
    }

    #[tokio::test]
    async fn no_classifier_never_answers() {
        // The disabled default: no answer, so callers keep their
        // pre-classifier behavior.
        let classifier = NoClassifier::new();
        assert!(classifier
            .classify("billed twice, refund please", &billing_choice())
            .await
            .is_none());
    }

    #[test]
    fn classifier_status_defaults_to_disabled_and_serializes_lowercase() {
        assert_eq!(ClassifierStatus::default(), ClassifierStatus::Disabled);
        // The frontend compares plain lowercase strings.
        assert_eq!(
            serde_json::to_value(ClassifierStatus::Disabled).unwrap(),
            serde_json::json!("disabled")
        );
        assert_eq!(
            serde_json::to_value(ClassifierStatus::Ready).unwrap(),
            serde_json::json!("ready")
        );
        assert_eq!(
            serde_json::to_value(ClassifierStatus::Failed).unwrap(),
            serde_json::json!("failed")
        );
        // The managed-runtime lifecycle variants: bare strings for the unit
        // states, an object for the progress-carrying one (the EmbedderStatus
        // `downloading` shape).
        assert_eq!(
            serde_json::to_value(ClassifierStatus::Installing).unwrap(),
            serde_json::json!("installing")
        );
        assert_eq!(
            serde_json::to_value(ClassifierStatus::Starting).unwrap(),
            serde_json::json!("starting")
        );
        assert_eq!(
            serde_json::to_value(ClassifierStatus::Downloading {
                label: "runtime".into(),
                progress: 0.5
            })
            .unwrap(),
            serde_json::json!({"downloading": {"label": "runtime", "progress": 0.5}})
        );
        // And the JSON shape round-trips back.
        let back: ClassifierStatus =
            serde_json::from_value(serde_json::json!({
                "downloading": {"label": "english", "progress": 0.25}
            }))
            .unwrap();
        assert_eq!(
            back,
            ClassifierStatus::Downloading {
                label: "english".into(),
                progress: 0.25
            }
        );
        // The fine-tune payload (the startup fine-tune hot-swap's own state).
        assert_eq!(
            serde_json::to_value(ClassifierStatus::FineTuning {
                label: "english".into()
            })
            .unwrap(),
            serde_json::json!({"finetuning": {"label": "english"}})
        );
        let back: ClassifierStatus =
            serde_json::from_value(serde_json::json!({"finetuning": {"label": "english"}}))
                .unwrap();
        assert_eq!(
            back,
            ClassifierStatus::FineTuning {
                label: "english".into()
            }
        );
    }

    #[test]
    fn questions_serialize_to_the_laya_wire_shape() {
        assert_eq!(
            serde_json::to_value(billing_choice()).unwrap(),
            serde_json::json!({
                "type": "choice",
                "instructions": "Which department should handle this?",
                "criteria": {
                    "billing": "invoices, payments, refunds",
                    "other": "everything else"
                }
            })
        );
        let score = Question::Score {
            instructions: "How urgent is this?".into(),
            criteria: vec!["not urgent".into(), "soon".into(), "critical".into()],
        };
        assert_eq!(
            serde_json::to_value(&score).unwrap(),
            serde_json::json!({
                "type": "score",
                "instructions": "How urgent is this?",
                "criteria": ["not urgent", "soon", "critical"]
            })
        );
        let noul = Question::NoUl {
            instructions: "Does the user threaten to cancel?".into(),
            criteria: None,
        };
        assert_eq!(
            serde_json::to_value(&noul).unwrap(),
            serde_json::json!({
                "type": "noul",
                "instructions": "Does the user threaten to cancel?"
            })
        );
        // A noul with explicit option-text overrides carries them.
        let labelled = Question::NoUl {
            instructions: "Is this review positive?".into(),
            criteria: Some(BTreeMap::from([
                (
                    "true".to_string(),
                    "yes, the review is positive".to_string(),
                ),
                (
                    "false".to_string(),
                    "no, the review is negative".to_string(),
                ),
            ])),
        };
        assert_eq!(
            serde_json::to_value(&labelled).unwrap(),
            serde_json::json!({
                "type": "noul",
                "instructions": "Is this review positive?",
                "criteria": {
                    "true": "yes, the review is positive",
                    "false": "no, the review is negative"
                }
            })
        );
    }

    #[test]
    fn answer_confidence_reads_the_primitive() {
        let choice = Answer::Choice {
            label: "billing".into(),
            confidence: 0.94,
            probabilities: BTreeMap::from([("billing".to_string(), 0.94)]),
        };
        assert_eq!(choice.confidence(), 0.94);
        let score = Answer::Score {
            value: 1.84,
            confidence: 0.7,
        };
        assert_eq!(score.confidence(), 0.7);
        let noul = Answer::NoUl { probability: 0.892 };
        assert_eq!(noul.confidence(), 0.892);
    }

    #[test]
    fn answers_round_trip_through_serde() {
        let answer = Answer::Choice {
            label: "billing".into(),
            confidence: 0.94,
            probabilities: BTreeMap::from([("billing".to_string(), 0.94)]),
        };
        let json = serde_json::to_string(&answer).unwrap();
        assert_eq!(serde_json::from_str::<Answer>(&json).unwrap(), answer);
    }

    // ---- Laya HTTP backend: one-shot stub-server round trips --------------
    //
    // The stub mirrors `src/provider/openai/tests.rs` — a raw
    // `tokio::net::TcpListener` speaking just enough HTTP/1.1. The repo has no
    // mock-HTTP crates, and these tests need none.

    /// One request the stub server received.
    #[derive(Debug, Clone)]
    struct RecordedRequest {
        method: String,
        path: String,
        body: serde_json::Value,
        /// The `Authorization` header's value, if the request carried one
        /// (header names are case-insensitive; the value keeps its case).
        authorization: Option<String>,
    }

    /// A one-shot HTTP stub: serves one canned response (or never answers, for
    /// the timeout test) and records the request it saw.
    struct StubServer {
        addr: std::net::SocketAddr,
        request: Arc<std::sync::Mutex<Option<RecordedRequest>>>,
    }

    impl StubServer {
        /// Serve `status` + `body` for the first request, then stop.
        async fn start(status: u16, body: &'static str) -> Self {
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
                .await
                .expect("bind stub server");
            let addr = listener.local_addr().expect("stub server addr");
            let request = Arc::new(std::sync::Mutex::new(None));
            let recorded = Arc::clone(&request);
            tokio::spawn(async move {
                let (mut socket, _peer) = listener.accept().await.expect("accept");
                // Read the request head, then the body Content-Length promises.
                let mut buf = Vec::new();
                let mut chunk = [0u8; 4096];
                while !buf.windows(4).any(|w| w == b"\r\n\r\n") {
                    let n = socket.read(&mut chunk).await.expect("read head");
                    if n == 0 {
                        break;
                    }
                    buf.extend_from_slice(&chunk[..n]);
                }
                let head_end = buf
                    .windows(4)
                    .position(|w| w == b"\r\n\r\n")
                    .map(|p| p + 4)
                    .expect("request head terminator");
                let head = String::from_utf8_lossy(&buf[..head_end]).to_string();
                let content_length: usize = head
                    .lines()
                    .find_map(|l| {
                        let lower = l.to_ascii_lowercase();
                        lower
                            .strip_prefix("content-length:")
                            .and_then(|v| v.trim().parse().ok())
                    })
                    .unwrap_or(0);
                while buf.len() < head_end + content_length {
                    let n = socket.read(&mut chunk).await.expect("read body");
                    if n == 0 {
                        break;
                    }
                    buf.extend_from_slice(&chunk[..n]);
                }
                let mut request_line = head.lines().next().unwrap_or_default().split_whitespace();
                let method = request_line.next().unwrap_or_default().to_string();
                let path = request_line.next().unwrap_or_default().to_string();
                let parsed = serde_json::from_slice(&buf[head_end..head_end + content_length])
                    .unwrap_or(serde_json::Value::Null);
                // Header names are case-insensitive; the VALUE keeps its case,
                // so match the name lowercased and slice the original line.
                let authorization = head.lines().find_map(|line| {
                    let (name, value) = line.split_once(':')?;
                    name.trim()
                        .eq_ignore_ascii_case("authorization")
                        .then(|| value.trim().to_string())
                });
                *recorded.lock().expect("request lock") = Some(RecordedRequest {
                    method,
                    path,
                    body: parsed,
                    authorization,
                });

                let reason = if status == 200 { "OK" } else { "Error" };
                let response = format!(
                    "HTTP/1.1 {status} {reason}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
                socket
                    .write_all(response.as_bytes())
                    .await
                    .expect("write response");
                socket.shutdown().await.expect("shutdown");
            });
            Self { addr, request }
        }

        /// Accept one connection and never answer it — the client must hit its
        /// own timeout. Held far longer than any test's timeout.
        async fn start_hanging() -> Self {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
                .await
                .expect("bind stub server");
            let addr = listener.local_addr().expect("stub server addr");
            tokio::spawn(async move {
                let (_socket, _peer) = listener.accept().await.expect("accept");
                tokio::time::sleep(Duration::from_secs(30)).await;
            });
            Self {
                addr,
                request: Arc::new(std::sync::Mutex::new(None)),
            }
        }

        /// The `laya-serve`-style base URL for this stub.
        fn base_url(&self) -> String {
            format!("http://{}", self.addr)
        }

        /// The request received so far, if any.
        fn recorded(&self) -> Option<RecordedRequest> {
            self.request.lock().expect("request lock").clone()
        }
    }

    /// A Laya backend pointed at `endpoint` with `timeout`, on a fresh status.
    fn laya_classifier(
        endpoint: &str,
        timeout: Duration,
    ) -> (LayaClassifier, Arc<RwLock<ClassifierStatus>>) {
        let status = Arc::new(RwLock::new(ClassifierStatus::Disabled));
        let classifier = LayaClassifier::with_timeout(endpoint, Arc::clone(&status), timeout)
            .expect("build Laya classifier");
        (classifier, status)
    }

    #[tokio::test]
    async fn probe_keeps_the_status_and_never_the_key() {
        let server = StubServer::start(401, r#"{"error":"bad key"}"#).await;
        let (classifier, _status) = laya_classifier(&server.base_url(), Duration::from_secs(5));
        let classifier = classifier.with_api_key(Some("k-secret".into()));
        let err = classifier.probe().await.expect_err("a 401 fails the probe");
        assert!(err.contains("401"), "{err}");
        assert!(!err.contains("k-secret"), "{err}");
        let request = server.recorded().expect("the stub saw the probe");
        assert_eq!(request.path, LAYA_SYSTEMONE_PATH);
        assert_eq!(request.authorization.as_deref(), Some("Bearer k-secret"));

        let ok = StubServer::start(
            200,
            r#"{"answers":{"question":{"choice":"check","confidence":0.9}}}"#,
        )
        .await;
        let (classifier, _status) = laya_classifier(&ok.base_url(), Duration::from_secs(5));
        assert_eq!(classifier.probe().await, Ok(()));

        let empty = StubServer::start(200, r#"{"answers":{}}"#).await;
        let (classifier, _status) = laya_classifier(&empty.base_url(), Duration::from_secs(5));
        assert_eq!(
            classifier.probe().await,
            Err("no answer in the response".to_string())
        );
    }

    #[tokio::test]
    async fn laya_classifier_round_trips_a_choice_question() {
        // The acceptance test from backlog bb54bdcc: with Laya enabled, a
        // choice question round-trips end to end against a stub endpoint.
        let server = StubServer::start(
            200,
            r#"{"model":"english","answers":{"question":{"choice":"billing","confidence":0.94,"probabilities":{"billing":0.94,"other":0.06}}},"usage":{"input_tokens":9,"output_tokens":2}}"#,
        )
        .await;
        // A trailing slash on the configured endpoint must not double up.
        let (classifier, status) =
            laya_classifier(&format!("{}/", server.base_url()), Duration::from_secs(5));

        let answer = classifier
            .classify("billed twice, refund please", &billing_choice())
            .await
            .expect("a choice answer");
        assert_eq!(
            answer,
            Answer::Choice {
                label: "billing".into(),
                confidence: 0.94,
                probabilities: BTreeMap::from([
                    ("billing".to_string(), 0.94),
                    ("other".to_string(), 0.06),
                ]),
            }
        );
        // A successful round-trip flips the shared status to Ready.
        assert_eq!(*status.read().expect("status lock"), ClassifierStatus::Ready);

        // The stub saw the pinned Jev-compatible wire shape.
        let request = server.recorded().expect("recorded request");
        assert_eq!(request.method, "POST");
        assert_eq!(request.path, "/v1/systemone");
        assert_eq!(
            request.body,
            serde_json::json!({
                "state": "billed twice, refund please",
                "questions": {
                    "question": {
                        "type": "choice",
                        "instructions": "Which department should handle this?",
                        "criteria": {
                            "billing": "invoices, payments, refunds",
                            "other": "everything else"
                        }
                    }
                }
            })
        );
    }

    // ---- The optional bearer key (a hosted Jev-compatible endpoint) -------

    /// The `laya-serve` choice answer the key tests reuse: only the header
    /// matters, so one canned body serves them all.
    const CHOICE_ANSWER_BODY: &str = r#"{"model":"english","answers":{"question":{"choice":"billing","confidence":0.94,"probabilities":{"billing":0.94,"other":0.06}}}}"#;

    #[tokio::test]
    async fn laya_sends_bearer_when_api_key_set() {
        // TypeSafe's Jev serves the same `/v1/systemone` shape as `laya-serve`
        // but requires a bearer key: the key travels as the `Authorization`
        // header and the answer still parses as usual.
        let server = StubServer::start(200, CHOICE_ANSWER_BODY).await;
        let (classifier, status) = laya_classifier(&server.base_url(), Duration::from_secs(5));
        let classifier = classifier.with_api_key(Some("k1".to_string()));

        let answer = classifier
            .classify("billed twice, refund please", &billing_choice())
            .await
            .expect("a choice answer");
        assert!(matches!(answer, Answer::Choice { ref label, .. } if label == "billing"));
        assert_eq!(*status.read().expect("status lock"), ClassifierStatus::Ready);

        let request = server.recorded().expect("recorded request");
        assert_eq!(request.authorization.as_deref(), Some("Bearer k1"));
    }

    #[tokio::test]
    async fn laya_sends_no_auth_header_without_key() {
        // A local `laya-serve` needs no key, so the default client's request
        // carries no `Authorization` header — as it did before the key existed.
        let server = StubServer::start(200, CHOICE_ANSWER_BODY).await;
        let (classifier, _status) = laya_classifier(&server.base_url(), Duration::from_secs(5));

        let answer = classifier
            .classify("billed twice, refund please", &billing_choice())
            .await
            .expect("a choice answer");
        assert!(matches!(answer, Answer::Choice { ref label, .. } if label == "billing"));

        let request = server.recorded().expect("recorded request");
        assert_eq!(request.authorization, None);
    }

    #[tokio::test]
    async fn with_api_key_blank_is_none() {
        // An unset or empty environment variable arrives as a blank key and
        // must not add a header: `with_api_key` normalizes it to `None`.
        let server = StubServer::start(200, CHOICE_ANSWER_BODY).await;
        let (classifier, _status) = laya_classifier(&server.base_url(), Duration::from_secs(5));
        let classifier = classifier.with_api_key(Some("   ".to_string()));

        classifier
            .classify("billed twice, refund please", &billing_choice())
            .await
            .expect("a choice answer");

        let request = server.recorded().expect("recorded request");
        assert_eq!(request.authorization, None);
    }

    #[tokio::test]
    async fn laya_sends_model_when_set() {
        let server = StubServer::start(200, CHOICE_ANSWER_BODY).await;
        let (classifier, _status) = laya_classifier(&server.base_url(), Duration::from_secs(5));
        let classifier = classifier.with_model(Some("jev-latest".to_string()));

        classifier
            .classify("billed twice, refund please", &billing_choice())
            .await
            .expect("a choice answer");

        let body = server.recorded().expect("recorded request").body;
        assert_eq!(body["model"], "jev-latest");
        assert!(body.get("state").is_some() && body.get("questions").is_some());
    }

    #[tokio::test]
    async fn laya_omits_model_without_it() {
        let server = StubServer::start(200, CHOICE_ANSWER_BODY).await;
        let (classifier, _status) = laya_classifier(&server.base_url(), Duration::from_secs(5));

        classifier
            .classify("billed twice, refund please", &billing_choice())
            .await
            .expect("a choice answer");

        let body = server.recorded().expect("recorded request").body;
        assert!(body.get("model").is_none());
    }

    #[tokio::test]
    async fn with_model_blank_is_none() {
        let server = StubServer::start(200, CHOICE_ANSWER_BODY).await;
        let (classifier, _status) = laya_classifier(&server.base_url(), Duration::from_secs(5));
        let classifier = classifier.with_model(Some("   ".to_string()));
        assert_eq!(classifier.model, None);

        classifier
            .classify("billed twice, refund please", &billing_choice())
            .await
            .expect("a choice answer");
        let body = server.recorded().expect("recorded request").body;
        assert!(body.get("model").is_none());
    }

    // ---- The compound (multi-question) ask --------------------------------

    /// A minimal choice question: the compound tests care about the keys and
    /// the labels, not the question prose.
    fn tiny_question(instructions: &str) -> Question {
        Question::Choice {
            instructions: instructions.to_string(),
            criteria: BTreeMap::from([
                ("a".to_string(), "first option".to_string()),
                ("b".to_string(), "second option".to_string()),
            ]),
        }
    }

    /// A labelled choice answer without a distribution.
    fn bare_choice(label: &str, confidence: f64) -> Option<Answer> {
        Some(Answer::Choice {
            label: label.to_string(),
            confidence,
            probabilities: BTreeMap::new(),
        })
    }

    /// A backend that answers one question at a time — the shape the trait's
    /// default `classify_many` must keep working. Counts its calls so the
    /// fan-out is observable.
    struct CountingClassifier {
        calls: std::sync::atomic::AtomicUsize,
    }

    #[async_trait]
    impl Classifier for CountingClassifier {
        async fn classify(&self, _state: &str, _question: &Question) -> Option<Answer> {
            self.calls
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            bare_choice("a", 0.9)
        }
    }

    #[tokio::test]
    async fn laya_classify_many_sends_one_request_for_all_questions() {
        // The compound form the reflex call rides on (backlog a8495cc1): three
        // typed questions about ONE state, answered in ONE round-trip. The stub
        // serves exactly one connection, so a per-question implementation would
        // fail to collect all three answers here.
        let server = StubServer::start(
            200,
            r#"{"model":"english","answers":{
                "complexity":{"choice":"medium","confidence":0.91},
                "action":{"choice":"verify","confidence":0.88},
                "risk_flag":{"choice":"none","confidence":0.95}}}"#,
        )
        .await;
        let (classifier, status) = laya_classifier(&server.base_url(), Duration::from_secs(5));

        let answers = classifier
            .classify_many(
                "step 3 of the plan",
                &[
                    ("complexity", tiny_question("How complex is this?")),
                    ("action", tiny_question("What should happen next?")),
                    ("risk_flag", tiny_question("Any risk?")),
                ],
            )
            .await;

        assert_eq!(answers.len(), 3);
        assert_eq!(answers[0], bare_choice("medium", 0.91));
        assert_eq!(answers[1], bare_choice("verify", 0.88));
        assert_eq!(answers[2], bare_choice("none", 0.95));
        assert_eq!(*status.read().expect("status lock"), ClassifierStatus::Ready);

        // The wire body carries every question under its own key.
        let request = server.recorded().expect("recorded request");
        assert_eq!(request.method, "POST");
        assert_eq!(request.path, "/v1/systemone");
        assert_eq!(
            request.body.get("state"),
            Some(&serde_json::json!("step 3 of the plan"))
        );
        let questions = request
            .body
            .get("questions")
            .and_then(|q| q.as_object())
            .expect("questions map");
        assert_eq!(questions.len(), 3);
        for key in ["complexity", "action", "risk_flag"] {
            assert!(
                questions.get(key).is_some(),
                "missing question key {key} on the wire"
            );
        }
    }

    #[tokio::test]
    async fn laya_classify_many_missing_answer_keeps_slot_none_and_fails_status() {
        // A partial response: the answered slot is usable, the one the backend
        // left out is `None`, and the status is `Failed` — the ask deviated
        // from the protocol, so the shared status must not claim `Ready`.
        let server = StubServer::start(
            200,
            r#"{"answers":{"complexity":{"choice":"small","confidence":0.9}}}"#,
        )
        .await;
        let (classifier, status) = laya_classifier(&server.base_url(), Duration::from_secs(5));

        let answers = classifier
            .classify_many(
                "tiny edit",
                &[
                    ("complexity", tiny_question("How complex is this?")),
                    ("risk_flag", tiny_question("Any risk?")),
                ],
            )
            .await;

        assert_eq!(answers[0], bare_choice("small", 0.9));
        assert_eq!(answers[1], None);
        assert_eq!(
            *status.read().expect("status lock"),
            ClassifierStatus::Failed
        );
    }

    #[tokio::test]
    async fn classify_many_default_loops_classify_per_question() {
        // The default batch implementation asks one question at a time, so a
        // backend that cannot batch (the kNN overlay, `NoClassifier`, a test
        // stub) stays correct unchanged.
        let classifier = CountingClassifier {
            calls: std::sync::atomic::AtomicUsize::new(0),
        };
        let answers = classifier
            .classify_many(
                "state",
                &[
                    ("complexity", tiny_question("How complex is this?")),
                    ("action", tiny_question("What should happen next?")),
                    ("risk_flag", tiny_question("Any risk?")),
                ],
            )
            .await;

        assert_eq!(
            classifier.calls.load(std::sync::atomic::Ordering::Relaxed),
            3
        );
        assert_eq!(answers.len(), 3);
        assert!(answers.iter().all(Option::is_some));
    }

    #[test]
    fn laya_parse_maps_each_primitive() {
        // The response mapping, pinned per primitive (the Jev-compatible
        // `answers` shape `laya-serve` returns).
        let choice = billing_choice();
        let body = serde_json::json!({
            "answers": {"question": {"choice": "billing", "confidence": 0.94,
                "probabilities": {"billing": 0.94, "other": 0.06}}}
        });
        assert_eq!(
            LayaClassifier::parse_answer(&choice, &body),
            Some(Answer::Choice {
                label: "billing".into(),
                confidence: 0.94,
                probabilities: BTreeMap::from([
                    ("billing".to_string(), 0.94),
                    ("other".to_string(), 0.06),
                ]),
            })
        );

        let score = Question::Score {
            instructions: "How urgent is this?".into(),
            criteria: vec!["not urgent".into(), "soon".into(), "critical".into()],
        };
        // A missing confidence reads as 0.0 — callers gate on it, so an
        // unreported confidence is never trusted.
        let body = serde_json::json!({"answers": {"question": {"score": 1.5}}});
        assert_eq!(
            LayaClassifier::parse_answer(&score, &body),
            Some(Answer::Score {
                value: 1.5,
                confidence: 0.0,
            })
        );

        let noul = Question::NoUl {
            instructions: "Does the user threaten to cancel?".into(),
            criteria: None,
        };
        let body = serde_json::json!({"answers": {"question": {"noul": 0.892}}});
        assert_eq!(
            LayaClassifier::parse_answer(&noul, &body),
            Some(Answer::NoUl { probability: 0.892 })
        );

        // Failure-protected: no answer for our key, a mismatched primitive, or
        // no `answers` block at all ⇒ None.
        assert_eq!(
            LayaClassifier::parse_answer(&choice, &serde_json::json!({"answers": {}})),
            None
        );
        assert_eq!(
            LayaClassifier::parse_answer(
                &choice,
                &serde_json::json!({"answers": {"question": {"noul": 0.5}}})
            ),
            None
        );
        assert_eq!(
            LayaClassifier::parse_answer(&choice, &serde_json::json!({})),
            None
        );
    }

    #[tokio::test]
    async fn laya_malformed_response_yields_none_and_failed_status() {
        let server = StubServer::start(200, "not json at all").await;
        let (classifier, status) = laya_classifier(&server.base_url(), Duration::from_secs(5));
        assert!(classifier
            .classify("billed twice", &billing_choice())
            .await
            .is_none());
        assert_eq!(
            *status.read().expect("status lock"),
            ClassifierStatus::Failed
        );
    }

    #[tokio::test]
    async fn laya_http_error_yields_none_and_failed_status() {
        let server = StubServer::start(500, r#"{"detail":"inference failed"}"#).await;
        let (classifier, status) = laya_classifier(&server.base_url(), Duration::from_secs(5));
        assert!(classifier
            .classify("billed twice", &billing_choice())
            .await
            .is_none());
        assert_eq!(
            *status.read().expect("status lock"),
            ClassifierStatus::Failed
        );
    }

    #[tokio::test]
    async fn laya_timeout_yields_none_and_failed_status() {
        let server = StubServer::start_hanging().await;
        let (classifier, status) = laya_classifier(&server.base_url(), Duration::from_millis(200));
        assert!(classifier
            .classify("billed twice", &billing_choice())
            .await
            .is_none());
        assert_eq!(
            *status.read().expect("status lock"),
            ClassifierStatus::Failed
        );
    }

    #[tokio::test]
    async fn disabled_path_never_calls_http() {
        // The hard requirement's shape: with no Laya backend to route through
        // (disabled or unconfigured — `build_classifier` returns `None`;
        // `NoClassifier` stands in here as the explicit no-op), answering a
        // question opens no connection at all.
        let server = StubServer::start(200, r#"{"answers":{}}"#).await;
        let classifier = NoClassifier::new();
        assert!(classifier
            .classify("billed twice", &billing_choice())
            .await
            .is_none());
        // Give a would-be request time to arrive before declaring silence.
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(server.recorded().is_none());
    }
}
