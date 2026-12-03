use super::*;
use crate::storage::surreal::{take, time, Db, Failure};
use serde_json::json;

#[derive(Debug)]
pub(super) struct SurrealStorage(Db);

impl SurrealStorage {
    pub(super) fn new(db: Db) -> Self {
        Self(db)
    }
}

impl From<Failure> for JournalError {
    fn from(error: Failure) -> Self {
        Self::Io(error.0)
    }
}

impl JournalStorage for SurrealStorage {
    fn begin_intent(
        &self,
        card_id: &str,
        attempt_id: &str,
        tool: &str,
        args: &str,
        revision_before: &str,
    ) -> Result<Intent, JournalError> {
        let intent = Intent {
            id: format!("intent-{}", Uuid::new_v4()),
            card_id: card_id.into(),
            attempt_id: attempt_id.into(),
            tool: tool.into(),
            args: args.into(),
            revision_before: revision_before.into(),
            state: EffectState::Unknown,
            recorded_at: Utc::now(),
        };
        self.0.read().exec(
            "CREATE ONLY type::record('entropy_intent', $key) SET at=$at, data=$data RETURN NONE",
            json!({"key":intent.id, "at":time(intent.recorded_at), "data":intent}),
        ).map_err(JournalError::Io)?;
        Ok(intent)
    }

    fn finish_intent(
        &self,
        intent_id: &str,
        exit_status: i32,
        revision_after: &str,
        log_handle: &str,
    ) -> Result<Outcome, JournalError> {
        let outcome = Outcome {
            intent_id: intent_id.into(),
            exit_status,
            revision_after: revision_after.into(),
            log_handle: log_handle.into(),
            observed_at: Utc::now(),
        };
        self.0.transaction(|tx| {
            tx.create("entropy_outcome", intent_id, &outcome).map_err(JournalError::Io)?;
            tx.exec(
                "UPDATE ONLY type::record('entropy_intent', $id) SET data.state='Observed' RETURN NONE",
                json!({"id":intent_id}),
            ).map_err(JournalError::Io)?;
            Ok(outcome)
        })
    }

    fn unresolved(&self) -> Result<Vec<Intent>, JournalError> {
        self.0
            .read()
            .value(
                "SELECT VALUE data FROM entropy_intent WHERE data.state='Unknown' ORDER BY at, id",
                json!({}),
            )
            .map_err(JournalError::Io)
    }

    fn reconcile(
        &self,
        intent: &Intent,
        observed_revision: &str,
        log_exists: bool,
    ) -> Result<RecoveryAction, JournalError> {
        if observed_revision != intent.revision_before || log_exists {
            self.finish_intent(&intent.id, 0, observed_revision, "recovered-log")?;
            return Ok(RecoveryAction::ResumeObserved(intent.id.clone()));
        }
        self.0.read().exec("UPDATE ONLY type::record('entropy_intent', $id) SET data.state='Retried' RETURN NONE",
            json!({"id":intent.id})).map_err(JournalError::Io)?;
        Ok(RecoveryAction::RetryUnknown(intent.id.clone()))
    }

    fn record_delta(&self, delta: &Delta) -> Result<(), JournalError> {
        self.0.transaction(|tx| {
            let seq = tx.next("journal_delta").map_err(JournalError::Io)?;
            tx.exec(
                "CREATE ONLY type::record('entropy_delta', $seq) SET data=$data, at=$at, seq=$seq RETURN NONE",
                json!({"data":delta,"at":time(Utc::now()),"seq":seq}),
            ).map_err(JournalError::Io)
        })
    }

    fn record_check(&self, check: &Check) -> Result<(), JournalError> {
        self.0.transaction(|tx| {
            let seq = tx.next("journal_check").map_err(JournalError::Io)?;
            tx.exec(
                "CREATE ONLY type::record('entropy_check', $seq) SET data=$data, at=$at, seq=$seq RETURN NONE",
                json!({"data":check,"at":time(check.recorded_at),"seq":seq}),
            ).map_err(JournalError::Io)
        })
    }

    fn ask(&self, card_id: &str, prompt: &str) -> Result<Question, JournalError> {
        let question = Question {
            id: format!("q-{}", Uuid::new_v4()),
            card_id: card_id.into(),
            prompt: prompt.into(),
            answer: None,
            unread: true,
            asked_at: Utc::now(),
        };
        self.0.read().exec(
            "CREATE ONLY type::record('entropy_question', $key) SET data=$data, at=$at RETURN NONE",
            json!({"key":question.id,"data":question,"at":time(question.asked_at)}),
        ).map_err(JournalError::Io)?;
        Ok(question)
    }

    fn answer(&self, id: &str, answer: &str) -> Result<(), JournalError> {
        self.0.read().exec("UPDATE ONLY type::record('entropy_question', $id) SET data.answer=$answer, data.unread=false RETURN NONE",
            json!({"id":id,"answer":answer})).map_err(JournalError::Io)
    }

    fn recover(&self, card_id: &str) -> Result<RecoveryState, JournalError> {
        let mut rows = self.0.read().run(
            "BEGIN;
             SELECT VALUE data FROM entropy_delta WHERE data.card_id=$card ORDER BY at, seq;
             SELECT VALUE data FROM entropy_check WHERE data.card_id=$card ORDER BY at, seq;
             SELECT VALUE data FROM entropy_question WHERE data.card_id=$card AND data.unread ORDER BY at, id;
             SELECT VALUE data.id FROM entropy_intent WHERE data.card_id=$card AND data.state='Unknown' AND !string::starts_with(data.tool,'publish.') ORDER BY at, id LIMIT 1;
             COMMIT;",
            json!({"card":card_id}),
        ).map_err(JournalError::Io)?;
        let patch = take(&mut rows, 1).map_err(JournalError::Io)?;
        let checks: Vec<Check> = take(&mut rows, 2).map_err(JournalError::Io)?;
        let unread_questions: Vec<Question> = take(&mut rows, 3).map_err(JournalError::Io)?;
        let unresolved: Vec<String> = take(&mut rows, 4).map_err(JournalError::Io)?;
        let next_action = if let Some(item) = unread_questions.first() {
            RecoveryAction::AwaitAnswer(item.id.clone())
        } else if let Some(id) = unresolved.into_iter().next() {
            RecoveryAction::RetryUnknown(id)
        } else if !checks.is_empty() {
            RecoveryAction::AwaitReview
        } else {
            RecoveryAction::Dispatch
        };
        Ok(RecoveryState {
            patch,
            checks,
            unread_questions,
            next_action,
        })
    }
}
