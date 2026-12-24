use super::*;

pub(super) const YES: QuestionPanelOption<'static> = QuestionPanelOption {
    label: "Yes",
    description: Some("go ahead"),
    is_freeform: false,
};

pub(super) const NO: QuestionPanelOption<'static> = QuestionPanelOption {
    label: "No",
    description: None,
    is_freeform: false,
};

pub(super) const OTHER: QuestionPanelOption<'static> = QuestionPanelOption {
    label: FREEFORM_OPTION_LABEL,
    description: None,
    is_freeform: true,
};
