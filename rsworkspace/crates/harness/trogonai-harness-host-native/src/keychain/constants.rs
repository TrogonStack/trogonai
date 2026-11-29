use std::time::Duration;

/// What this backend is called where a person is told where their key lives.
pub const BACKEND_LABEL: &str = "macOS Keychain";

/// The Keychain service the gateway credential is kept under.
pub const SERVICE_NAME: &str = "TROGONAI_AI_GATEWAY_API_KEY";

/// What the keychain service of a configured provider's saved key starts
/// with. The provider id follows it.
pub const PROVIDER_KEY_SERVICE_PREFIX: &str = "TROGONAI_PROVIDER_API_KEY_";

/// The Keychain service the MCP credential store is kept under.
pub const MCP_CREDENTIALS_SERVICE_NAME: &str = "TROGONAI_MCP_OAUTH_CREDENTIALS_V1";

/// The Keychain service a gateway OAuth session is kept under.
pub const OAUTH_SESSION_SERVICE_NAME: &str = "TROGONAI_OAUTH_SESSION_V1";

/// How large the MCP credential store is allowed to grow.
///
/// It holds every OAuth session every configured MCP server has handed back, so
/// it is bounded rather than sized: a store that has grown past a megabyte is a
/// store something is wrong with, and reading it into memory anyway is how one
/// wrong entry becomes an unbounded read.
pub const MAX_MCP_CREDENTIALS_BYTES: usize = 1024 * 1024;

/// How large an OAuth session blob is allowed to grow.
pub const MAX_OAUTH_SESSION_BYTES: usize = 64 * 1024;

/// How long a Keychain child is given before it is ended.
///
/// The framework prompts for permission the first time a new binary reaches an
/// item, and a prompt nobody is there to answer would otherwise hold the call
/// open forever.
pub const KEYCHAIN_TIMEOUT: Duration = Duration::from_secs(10);

/// The longest account name that can be looked up.
pub(super) const MAX_ACCOUNT_BYTES: usize = 256;

/// The variable that names the account, when anything does.
pub(super) const ACCOUNT_VARIABLE: &str = "USER";

/// The trace scope every step of a read, a write or a delete is recorded under.
pub(super) const TRACE_SCOPE: &str = "keychain";

/// The Keychain command line tool.
pub(super) const SECURITY_PROGRAM: &str = "/usr/bin/security";

/// The terminal-driving interpreter a write is bridged through.
pub(super) const EXPECT_PROGRAM: &str = "/usr/bin/expect";

/// The scripting host the Security framework is reached through.
pub(super) const OSASCRIPT_PROGRAM: &str = "/usr/bin/osascript";

/// The program that names the account of the user running this process.
pub(super) const ID_PROGRAM: &str = "/usr/bin/id";

/// What `security` says on the one failure that is absence rather than error.
pub(super) const NOT_FOUND_MARKER: &str = "could not be found";

/// The value that means the deletion removed something.
pub(super) const DELETED_MARKER: &[u8] = b"1";

/// The value that means there was nothing to remove.
pub(super) const ABSENT_MARKER: &[u8] = b"0";

/// Drives `security add-generic-password` through its interactive prompts.
///
/// The account, the service and the secret arrive on stdin, each preceded by its
/// length on a line of its own, so a value carrying a newline is still one
/// value. `log_user 0` keeps the secret off the transcript and the ten-second
/// timeout keeps a prompt that never arrives from holding the write open.
pub(super) const STORE_VALUE_SCRIPT: &str = r#"log_user 0
set timeout 10
fconfigure stdin -translation binary -encoding binary
set account_length [gets stdin]
set service_length [gets stdin]
set secret_length [gets stdin]
set account [read stdin $account_length]
set service [read stdin $service_length]
set secret [read stdin $secret_length]
spawn -noecho /usr/bin/security add-generic-password -a $account -s $service -U -w
expect {
    -exact "password data for new item:" {}
    timeout { exit 124 }
    eof { exit 1 }
}
send -- "$secret\r"
expect {
    -exact "retype password for new item:" {}
    timeout { exit 124 }
    eof { exit 1 }
}
send -- "$secret\r"
expect {
    eof {}
    timeout { exit 124 }
}
set result [wait]
if {![string is integer -strict [lindex $result 3]]} { exit 1 }
exit [lindex $result 3]"#;

/// Reads, writes and removes one Keychain item through the Security framework.
///
/// The operation, the account and the service are argv; the value only ever
/// travels on stdin or stdout. A missing item is a status of `-25300`, which
/// each operation answers in its own way: a read says nothing, a write adds
/// rather than updates, and a delete reports that there was nothing there.
pub(super) const MCP_KEYCHAIN_SCRIPT: &str = r#"ObjC.import("Security");
ObjC.import("Foundation");
const object = (value) => ObjC.castRefToObject(value);
function query(account, service) {
    const value = $.NSMutableDictionary.alloc.init;
    value.setObjectForKey(object($.kSecClassGenericPassword), object($.kSecClass));
    value.setObjectForKey($(account), object($.kSecAttrAccount));
    value.setObjectForKey($(service), object($.kSecAttrService));
    return value;
}
function failed(status) {
    throw new Error("keychain status=" + status);
}
function run(argv) {
    const operation = argv[0];
    const value = query(argv[1], argv[2]);
    if (operation === "presence") {
        const status = $.SecItemCopyMatching(value, Ref());
        if (status === 0) return "present";
        if (status === -25300) return "missing";
        failed(status);
    }
    if (operation === "load") {
        value.setObjectForKey($.NSNumber.numberWithBool(true), object($.kSecReturnData));
        value.setObjectForKey(object($.kSecMatchLimitOne), object($.kSecMatchLimit));
        const result = Ref();
        const status = $.SecItemCopyMatching(value, result);
        if (status === -25300) return;
        if (status !== 0) failed(status);
        $.NSFileHandle.fileHandleWithStandardOutput.writeData(
            ObjC.castRefToObject(result[0]),
        );
        return;
    }
    if (operation === "store") {
        const secret = $.NSFileHandle.fileHandleWithStandardInput.readDataToEndOfFile;
        if (secret.length === 0) failed(-50);
        const update = $.NSMutableDictionary.alloc.init;
        update.setObjectForKey(secret, object($.kSecValueData));
        const updateStatus = $.SecItemUpdate(value, update);
        if (updateStatus === 0) return;
        if (updateStatus !== -25300) failed(updateStatus);
        value.setObjectForKey(secret, object($.kSecValueData));
        const addStatus = $.SecItemAdd(value, null);
        if (addStatus !== 0) failed(addStatus);
        return;
    }
    if (operation === "delete") {
        const status = $.SecItemDelete(value);
        if (status === 0) return "1";
        if (status === -25300) return "0";
        failed(status);
    }
    failed(-50);
}"#;
