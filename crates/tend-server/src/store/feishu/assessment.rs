use protocol::WorkspaceStamp;
use serde::{Deserialize, Serialize};

#[derive(Clone, Deserialize, Serialize)]
pub(crate) struct AssessmentRecoveryProof {
    pub home: WorkspaceStamp,
    pub input_sha256: String,
}
