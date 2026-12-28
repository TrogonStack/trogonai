import Darwin
import Foundation
import OpenDirectory

struct SetupError: Error, CustomStringConvertible {
    let description: String
    init(_ message: String) { description = message }
}

struct WorkerAccount {
    let name = "_trogonsandbox"
    let uid: uid_t
    let gid: gid_t = 20
    let home: String
    let apply: Bool

    init(_ args: [String], parent: String = "/Users") throws {
        guard args.count == 2, ["--preview", "--create"].contains(args[0]),
              let id = uid_t(args[1]), (400...499).contains(id) else {
            throw SetupError("Usage: worker-account (--preview|--create) UID (400 through 499)")
        }
        uid = id
        apply = args[0] == "--create"
        home = parent + "/trogonsandbox"
    }

    var attributes: [String: [String]] {
        [
            kODAttributeTypeUniqueID: [String(uid)],
            kODAttributeTypePrimaryGroupID: [String(gid)],
            kODAttributeTypeNFSHomeDirectory: [home],
            kODAttributeTypeUserShell: ["/usr/bin/false"],
            "dsAttrTypeNative:IsHidden": ["1"],
            "dsAttrTypeNative:passwd": ["*"],
        ]
    }

    func checkDirectory() throws {
        let node = try ODNode(session: ODSession.default(), type: UInt32(kODNodeTypeAuthentication))
        for (key, value) in [(kODAttributeTypeRecordName, name), (kODAttributeTypeUniqueID, String(uid))] {
            let query = try ODQuery(node: node, forRecordTypes: kODRecordTypeUsers,
                                    attribute: key, matchType: UInt32(kODMatchEqualTo),
                                    queryValues: value, returnAttributes: kODAttributeTypeRecordName,
                                    maximumResults: 1)
            guard try query.resultsAllowingPartial(false).isEmpty else {
                throw SetupError("An account already uses \(value). Check the directory before continuing.")
            }
        }
    }

    func createRecord() throws {
        let local = try ODNode(session: ODSession.default(), name: "/Local/Default")
        let record = try local.createRecord(withRecordType: kODRecordTypeUsers, name: name,
                                            attributes: attributes)
        for (key, expected) in attributes {
            guard try record.values(forAttribute: key) as? [String] == expected else {
                throw SetupError("Check the new account attribute \(key).")
            }
        }
        guard let user = getpwnam(name), user.pointee.pw_uid == uid,
              let owner = getpwuid(uid), String(cString: owner.pointee.pw_name) == name else {
            throw SetupError("Check the new account name and UID.")
        }
        var groups = [Int32](repeating: 0, count: 128)
        var count = Int32(groups.count)
        guard let admin = getgrnam("admin").map({ Int32($0.pointee.gr_gid) }),
              getgrouplist(name, Int32(gid), &groups, &count) >= 0,
              !groups.prefix(Int(count)).contains(admin) else {
            throw SetupError("Cannot confirm that the worker is outside the admin group.")
        }
    }

    func provision(create: () throws -> Void, assign: (Int32) throws -> Void) throws {
        var info = stat()
        guard lstat(home, &info) == -1, errno == ENOENT else {
            throw SetupError("Cannot reserve \(home). Check for an existing path.")
        }
        guard apply else { return }
        guard mkdir(home, 0o700) == 0 else { throw SetupError("Cannot create \(home).") }
        let fd = open(home, O_RDONLY | O_DIRECTORY | O_NOFOLLOW)
        guard fd >= 0 else { throw SetupError("Cannot open \(home).") }
        defer { close(fd) }
        // Keep the directory private to root until the account passes verification.
        try create()
        try assign(fd)
    }

    func run() throws {
        guard !apply || geteuid() == 0 else {
            throw SetupError("Account creation requires root. Use --preview to check the plan.")
        }
        var parent = stat()
        guard lstat("/Users", &parent) == 0, parent.st_uid == 0,
              parent.st_mode & S_IFMT == S_IFDIR, parent.st_mode & 0o022 == 0 else {
            throw SetupError("Check ownership and permissions on /Users.")
        }
        try checkDirectory()
        try provision(create: createRecord) { fd in
            guard fchmod(fd, 0o700) == 0, fchown(fd, uid, gid) == 0 else {
                throw SetupError("Cannot set ownership or permissions on \(home).")
            }
        }
        print("\(apply ? "Created" : "Would create") \(name) (UID \(uid), GID \(gid)) with home \(home)")
    }
}

#if !TESTING
@main
enum Setup {
    static func main() {
        do {
            try WorkerAccount(Array(CommandLine.arguments.dropFirst())).run()
        } catch {
            fputs("\(error)\n", stderr)
            exit(1)
        }
    }
}
#endif
