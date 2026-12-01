"""Parsing feature-flag values from configuration files."""

TRUE_WORDS = {"true", "on", "1"}
FALSE_WORDS = {"false", "off", "0"}


def parse_flag(text):
    """Return True or False for a flag value.

    Matching ignores surrounding whitespace and letter case. Any other
    value raises ValueError naming the value.
    """
    text = text.strip().lower()
    if text in TRUE_WORDS:
        return True
    if text in FALSE_WORDS:
        return False
    raise ValueError(f"not a flag value: {text!r}")
