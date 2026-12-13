import Darwin
import Foundation
import OpenDirectory

func expectFailure(_ action: () throws -> Void) {
    do {
        try action()
        fatalError("Expected setup to stop")
    } catch is SetupError {
        return
    } catch {
        fatalError("Unexpected error \(error)")
    }
}

@main
enum WorkerAccountTests {
    static func main() throws {
        for args in [[], ["--create"], ["--create", "0"], ["--create", "500"],
                     ["--other", "450"], ["--create", "450", "/tmp"]] {
            expectFailure { _ = try WorkerAccount(args) }
        }

        let files = FileManager.default
        let parent = files.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        try files.createDirectory(at: parent, withIntermediateDirectories: false)
        defer { try? files.removeItem(at: parent) }
        let preview = try WorkerAccount(["--preview", "450"], parent: parent.path)
        try preview.provision(create: { fatalError() }, assign: { _ in fatalError() })
        precondition(!files.fileExists(atPath: preview.home))

        let plan = try WorkerAccount(["--create", "450"], parent: parent.path)
        precondition(plan.attributes[kODAttributeTypeUserShell] == ["/usr/bin/false"])
        precondition(plan.attributes["dsAttrTypeNative:passwd"] == ["*"])
        precondition(plan.attributes["dsAttrTypeNative:IsHidden"] == ["1"])
        precondition(plan.attributes[kODAttributeTypePrimaryGroupID] == ["20"])
        try files.createSymbolicLink(atPath: plan.home, withDestinationPath: "missing")
        expectFailure {
            try plan.provision(create: { fatalError() }, assign: { _ in fatalError() })
        }
        try files.removeItem(atPath: plan.home)

        expectFailure {
            try plan.provision(create: { throw SetupError("Directory unavailable") },
                               assign: { _ in fatalError() })
        }
        expectFailure {
            try plan.provision(create: { fatalError() }, assign: { _ in fatalError() })
        }
        try files.removeItem(atPath: plan.home)
        var steps = [String]()
        try plan.provision(create: { steps.append("record") }) { fd in
            var info = stat()
            precondition(fstat(fd, &info) == 0 && info.st_mode & 0o777 == 0o700)
            steps.append("owner")
        }
        precondition(steps == ["record", "owner"])
        print("Darwin worker account checks passed")
    }
}
