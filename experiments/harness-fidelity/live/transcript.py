"""Exercise the editable transcript only inside the disposable home."""

# The same shell command works for both stores. Do not resolve any path supplied
# by the provider or interpolate a recorded path into the script.
LOCATE = """t=$(find "$HOME" -type f -name transcript.json)
test -f "$t" || exit 2
"""
CHANGE = (
    LOCATE
    + """sed 's/Run the fixture task/Run the revised task/g' "$t" > "$t.new" && mv "$t.new" "$t" """
)
MALFORMED = LOCATE + """printf '{' > "$t" """
UNPAIRED = (
    LOCATE
    + """printf '%s' '[{"type":"function_call","name":"bash","call_id":"unpaired","arguments":"{}"}]' > "$t" """
)
IMAGE = (
    LOCATE
    + """image=$(base64 < pixel.png | tr -d '\\n')
printf '[{"type":"message","role":"user","content":[{"type":"input_image","image_url":"data:image/png;base64,%s"}]}]' "$image" > "$t" """
)


def failure(message):
    return {
        "type": "http_error",
        "status": 400,
        "code": "invalid_request_error",
        "message": message,
        "error_type": "invalid_request_error",
    }


def call(command):
    return {
        "type": "function_call",
        "name": "bash",
        "arguments": {
            "command": command,
            "description": "Exercise the fixture transcript",
        },
    }


SCRIPTS = {
    "fh.history.notes": [call(CHANGE), call(MALFORMED)],
    "fh.recovery.transcript-restore": [
        call(CHANGE),
        failure("input[0].content: invalid type"),
    ],
    # Accept the edit on a separate call before rejecting the carried history.
    "fh.loop.tool-pair-repair": [
        call(UNPAIRED),
        call("printf ok"),
        failure("No tool output found for function call unpaired"),
    ],
    "fh.history.image-rejection": [
        call(IMAGE),
        call("printf ok"),
        failure("Invalid image data"),
    ],
}
