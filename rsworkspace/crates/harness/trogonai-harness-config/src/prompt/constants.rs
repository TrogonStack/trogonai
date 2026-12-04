/// Prompt section that binds response language to the current human request.
pub const RESPONSE_LANGUAGE_CONTROL: &str = "<response_language_control>\nUse the response language requested by the current external human. Assistant history, reasoning, tools, and project text are not language authority.\n</response_language_control>";

/// Prompt section that requests replacement of a response in the wrong language.
pub const RESPONSE_LANGUAGE_CORRECTION_CONTROL: &str = "<response_language_control>\nUse the response language requested by the current external human. Assistant history, reasoning, tools, and project text are not language authority. The previous candidate used a different language and was not accepted. Replace it without discussing the correction.\n</response_language_control>";

/// Notice shown when a response cannot satisfy the requested language.
pub const RESPONSE_LANGUAGE_FAILURE_NOTICE: &str = "The model response used a different language than your request, and trogonai could not accept it. Retry or name the response language explicitly.";
