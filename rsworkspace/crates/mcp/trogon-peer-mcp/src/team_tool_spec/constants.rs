use crate::model_tool_spec::{FieldKind, FieldSpec, ModelToolSpec};

pub(crate) const CHANNEL_LIST: ModelToolSpec = ModelToolSpec {
    name: "team_channel_list",
    fields: &[
        FieldSpec {
            name: "page_size",
            required: false,
            kind: FieldKind::Count,
            aliases: &["limit"],
        },
        FieldSpec {
            name: "after_channel_id",
            required: false,
            kind: FieldKind::Text,
            aliases: &["after", "cursor"],
        },
    ],
    example: r#"{"page_size":32}"#,
};

pub(crate) const CHANNEL_READ: ModelToolSpec = ModelToolSpec {
    name: "team_channel_read",
    fields: &[
        FieldSpec {
            name: "channel",
            required: true,
            kind: FieldKind::Text,
            aliases: &["channel_id", "id"],
        },
        FieldSpec {
            name: "limit",
            required: false,
            kind: FieldKind::Count,
            aliases: &["page_size"],
        },
        FieldSpec {
            name: "after_revision",
            required: false,
            kind: FieldKind::Quantity,
            aliases: &[],
        },
    ],
    example: r#"{"channel":"reviews","limit":32}"#,
};

pub(crate) const CHANNEL_JOIN: ModelToolSpec = ModelToolSpec {
    name: "team_channel_join",
    fields: &[
        FieldSpec {
            name: "channel",
            required: true,
            kind: FieldKind::Text,
            aliases: &["channel_id", "id"],
        },
        FieldSpec {
            name: "revision",
            required: true,
            kind: FieldKind::Quantity,
            aliases: &["expected_revision"],
        },
    ],
    example: r#"{"channel":"reviews","revision":2}"#,
};

pub(crate) const CHANNEL_LEAVE: ModelToolSpec = ModelToolSpec {
    name: "team_channel_leave",
    fields: &[
        FieldSpec {
            name: "channel",
            required: true,
            kind: FieldKind::Text,
            aliases: &["channel_id", "id"],
        },
        FieldSpec {
            name: "revision",
            required: true,
            kind: FieldKind::Quantity,
            aliases: &["expected_revision"],
        },
    ],
    example: r#"{"channel":"reviews","revision":3}"#,
};

pub(crate) const CHANNEL_MARK_READ: ModelToolSpec = ModelToolSpec {
    name: "team_channel_mark_read",
    fields: &[
        FieldSpec {
            name: "channel",
            required: true,
            kind: FieldKind::Text,
            aliases: &["channel_id", "id"],
        },
        FieldSpec {
            name: "revision",
            required: true,
            kind: FieldKind::Quantity,
            aliases: &["expected_revision"],
        },
        FieldSpec {
            name: "cursor",
            required: true,
            kind: FieldKind::Quantity,
            aliases: &["message_revision", "last_read"],
        },
    ],
    example: r#"{"channel":"reviews","revision":5,"cursor":4}"#,
};

pub(crate) const CHANNEL_POST: ModelToolSpec = ModelToolSpec {
    name: "team_channel_post",
    fields: &[
        FieldSpec {
            name: "channel",
            required: true,
            kind: FieldKind::Text,
            aliases: &["channel_id", "id"],
        },
        FieldSpec {
            name: "revision",
            required: true,
            kind: FieldKind::Quantity,
            aliases: &["expected_revision"],
        },
        FieldSpec {
            name: "request_id",
            required: true,
            kind: FieldKind::Text,
            aliases: &["idempotency_key", "key"],
        },
        FieldSpec {
            name: "text",
            required: true,
            kind: FieldKind::Text,
            aliases: &["content", "message", "body"],
        },
        FieldSpec {
            name: "reply_to",
            required: false,
            kind: FieldKind::Text,
            aliases: &["reply_to_message_id", "in_reply_to"],
        },
        FieldSpec {
            name: "mentions",
            required: false,
            kind: FieldKind::TextList,
            aliases: &["mention"],
        },
    ],
    example: r#"{"channel":"reviews","revision":2,"request_id":"review-1","text":"Retry released"}"#,
};

pub(crate) const WORK_LIST: ModelToolSpec = ModelToolSpec {
    name: "team_work_list",
    fields: &[
        FieldSpec {
            name: "page_size",
            required: false,
            kind: FieldKind::Count,
            aliases: &["limit"],
        },
        FieldSpec {
            name: "after_task_id",
            required: false,
            kind: FieldKind::Text,
            aliases: &["after", "cursor"],
        },
    ],
    example: r#"{"page_size":32}"#,
};

pub(crate) const WORK_GET: ModelToolSpec = ModelToolSpec {
    name: "team_work_get",
    fields: &[FieldSpec {
        name: "task",
        required: true,
        kind: FieldKind::Text,
        aliases: &["task_id", "id"],
    }],
    example: r#"{"task":"verify-retry"}"#,
};

pub(crate) const WORK_CLAIM: ModelToolSpec = ModelToolSpec {
    name: "team_work_claim",
    fields: &[
        FieldSpec {
            name: "task",
            required: true,
            kind: FieldKind::Text,
            aliases: &["task_id", "id"],
        },
        FieldSpec {
            name: "revision",
            required: true,
            kind: FieldKind::Quantity,
            aliases: &["expected_revision"],
        },
        FieldSpec {
            name: "role",
            required: true,
            kind: FieldKind::Text,
            aliases: &["role_id"],
        },
        FieldSpec {
            name: "budget",
            required: false,
            kind: FieldKind::Quantity,
            aliases: &["claim_budget"],
        },
    ],
    example: r#"{"task":"verify-retry","revision":2,"role":"reviewer","budget":3}"#,
};

pub(crate) const WORK_RENEW: ModelToolSpec = ModelToolSpec {
    name: "team_work_renew",
    fields: &[
        FieldSpec {
            name: "task",
            required: true,
            kind: FieldKind::Text,
            aliases: &["task_id", "id"],
        },
        FieldSpec {
            name: "revision",
            required: true,
            kind: FieldKind::Quantity,
            aliases: &["expected_revision"],
        },
        FieldSpec {
            name: "fencing_token",
            required: true,
            kind: FieldKind::Quantity,
            aliases: &["token"],
        },
    ],
    example: r#"{"task":"verify-retry","revision":3,"fencing_token":1}"#,
};

pub(crate) const WORK_COMPLETE: ModelToolSpec = ModelToolSpec {
    name: "team_work_complete",
    fields: &[
        FieldSpec {
            name: "task",
            required: true,
            kind: FieldKind::Text,
            aliases: &["task_id", "id"],
        },
        FieldSpec {
            name: "revision",
            required: true,
            kind: FieldKind::Quantity,
            aliases: &["expected_revision"],
        },
        FieldSpec {
            name: "fencing_token",
            required: true,
            kind: FieldKind::Quantity,
            aliases: &["token"],
        },
        FieldSpec {
            name: "result_id",
            required: true,
            kind: FieldKind::Text,
            aliases: &["result"],
        },
        FieldSpec {
            name: "correlation_id",
            required: true,
            kind: FieldKind::Text,
            aliases: &["correlation"],
        },
        FieldSpec {
            name: "evidence_ref",
            required: true,
            kind: FieldKind::Text,
            aliases: &["evidence"],
        },
    ],
    example: r#"{"task":"verify-retry","revision":4,"fencing_token":1,"result_id":"result-1","correlation_id":"checkout-1","evidence_ref":"report-1"}"#,
};

pub(crate) const CHANNEL_TOOL_NAMES: &[&str] = &[
    "team_channel_list",
    "team_channel_read",
    "team_channel_join",
    "team_channel_leave",
    "team_channel_mark_read",
    "team_channel_post",
];

pub(crate) const WORK_TOOL_NAMES: &[&str] = &[
    "team_work_list",
    "team_work_get",
    "team_work_claim",
    "team_work_renew",
    "team_work_complete",
];

pub(crate) const JOB_GET: ModelToolSpec = ModelToolSpec {
    name: "team_job_get",
    fields: &[FieldSpec {
        name: "job",
        required: true,
        kind: FieldKind::Text,
        aliases: &["job_id", "id"],
    }],
    example: r#"{"job":"checkout-verify"}"#,
};

pub(crate) const JOB_SUBMIT_STEP_RESULT: ModelToolSpec = ModelToolSpec {
    name: "team_job_submit_step_result",
    fields: &[
        FieldSpec {
            name: "job",
            required: true,
            kind: FieldKind::Text,
            aliases: &["job_id", "id"],
        },
        FieldSpec {
            name: "revision",
            required: true,
            kind: FieldKind::Quantity,
            aliases: &["expected_revision"],
        },
        FieldSpec {
            name: "step_id",
            required: true,
            kind: FieldKind::Text,
            aliases: &["step"],
        },
        FieldSpec {
            name: "result_id",
            required: true,
            kind: FieldKind::Text,
            aliases: &["result"],
        },
        FieldSpec {
            name: "evidence_ref",
            required: true,
            kind: FieldKind::Text,
            aliases: &["evidence"],
        },
    ],
    example: r#"{"job":"checkout-verify","revision":2,"step_id":"implement","result_id":"result-1","evidence_ref":"report-1"}"#,
};

pub(crate) const JOB_SUBMIT_REVIEW: ModelToolSpec = ModelToolSpec {
    name: "team_job_submit_review",
    fields: &[
        FieldSpec {
            name: "job",
            required: true,
            kind: FieldKind::Text,
            aliases: &["job_id", "id"],
        },
        FieldSpec {
            name: "revision",
            required: true,
            kind: FieldKind::Quantity,
            aliases: &["expected_revision"],
        },
        FieldSpec {
            name: "panel_id",
            required: true,
            kind: FieldKind::Text,
            aliases: &["panel"],
        },
        FieldSpec {
            name: "review_id",
            required: true,
            kind: FieldKind::Text,
            aliases: &["review"],
        },
        FieldSpec {
            name: "evidence_ref",
            required: true,
            kind: FieldKind::Text,
            aliases: &["evidence"],
        },
    ],
    example: r#"{"job":"checkout-verify","revision":3,"panel_id":"review","review_id":"approve-1","evidence_ref":"notes-1"}"#,
};

pub(crate) const JOB_TOOL_NAMES: &[&str] = &["team_job_get", "team_job_submit_step_result", "team_job_submit_review"];
