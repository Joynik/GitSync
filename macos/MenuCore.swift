import Darwin
import Foundation

struct RepositoryStatus: Decodable, Equatable {
    let name: String
    let message: String?
    let notify: Bool
    let syncing: Bool?
    let paused: Bool?
    let last_success: Int64?
    let recent: [SyncEntry]?
}

struct SyncEntry: Decodable, Equatable {
    let time: Int64
    let duration_ms: UInt64
    let branch: String
    let result: String
    let incoming: Int
    let outgoing: Int
    let retry: Int
    let changes: Changes

    struct Changes: Decodable, Equatable {
        let added: Int
        let modified: Int
        let deleted: Int
    }
}

struct MenuRequest: Codable, Sendable {
    enum Action: String, Codable, Sendable { case sync, pause, resume }
    let action: Action
    let path: String?

    func send(to directory: URL) throws {
        let name = String(DispatchTime.now().uptimeNanoseconds) + "-" + UUID().uuidString + ".json"
        try JSONEncoder().encode(self).write(to: directory.appendingPathComponent(name), options: .atomic)
    }
}

struct ServiceSnapshot: Decodable, Equatable {
    let pid: Int32
    let processStart: String

    enum CodingKeys: String, CodingKey {
        case pid, version, repositories
        case processStart = "process_start"
    }
    let version: String
    let repositories: [String: RepositoryStatus]

    var state: ServiceState {
        guard pid > 0, !processStart.isEmpty, !version.isEmpty else { return .unavailable }
        var info = proc_bsdinfo()
        let size = Int32(MemoryLayout<proc_bsdinfo>.size)
        guard proc_pidinfo(pid, PROC_PIDTBSDINFO, 0, &info, size) == size else {
            return kill(pid, 0) == -1 && errno == ESRCH ? .stopped : .unavailable
        }
        let start = "\(info.pbi_start_tvsec):\(info.pbi_start_tvusec)"
        return info.pbi_status != SZOMB && processStart == start ? .running(self) : .stopped
    }
}

enum ServiceState: Equatable {
    case unavailable, stopped, running(ServiceSnapshot)
}

struct SnapshotReader {
    // The service publishes snapshots by atomic rename. Recheck the process
    // even when the file hasn't changed, since a stopped service cannot write.
    private struct Revision: Equatable {
        let inode: UInt64
        let modified: Date?
        let size: UInt64?
    }

    private var revision: Revision?
    private var last: ServiceSnapshot?

    mutating func read(_ url: URL) -> ServiceState {
        do {
            let attributes = try FileManager.default.attributesOfItem(atPath: url.path)
            let current = (attributes[.systemFileNumber] as? NSNumber)?.uint64Value
            let stamp = current.map {
                Revision(inode: $0, modified: attributes[.modificationDate] as? Date,
                         size: (attributes[.size] as? NSNumber)?.uint64Value)
            }
            if stamp == nil || stamp != revision {
                last = try JSONDecoder().decode(ServiceSnapshot.self, from: Data(contentsOf: url))
                revision = stamp
            }
            return last?.state ?? .unavailable
        } catch {
            revision = nil
            return last?.state == .stopped ? .stopped : .unavailable
        }
    }
}

struct NotificationHistory {
    private var previous: [String: String] = [:]

    mutating func changes(_ current: [String: String]) -> [String: String] {
        defer { previous = current }
        return current.filter { previous[$0.key] != $0.value }
    }
}

enum ServiceCommand {
    // Run on a worker queue. A file avoids pipe backpressure and waiting
    // for inherited output descriptors after the command exits.
    static func run(_ executable: URL, _ arguments: [String], timeout: TimeInterval = 30, capture: Bool = false) -> String? {
        let path = FileManager.default.temporaryDirectory.appendingPathComponent("GitSync.XXXXXX")
        var template = Array(path.path.utf8CString)
        let fd = mkstemp(&template)
        guard fd >= 0 else { return "Cannot create temporary command output." }
        let output = FileHandle(fileDescriptor: fd, closeOnDealloc: true)
        defer { try? output.close() }
        guard unlink(template) == 0 else { return "Cannot unlink temporary command output." }

        let process = Process()
        process.executableURL = executable
        process.arguments = arguments
        process.standardInput = FileHandle.nullDevice
        process.standardOutput = output
        process.standardError = output
        let finished = DispatchSemaphore(value: 0)
        process.terminationHandler = { _ in finished.signal() }
        do {
            try process.run()
            if finished.wait(timeout: .now() + timeout) == .timedOut {
                if process.isRunning { process.terminate() }
                if finished.wait(timeout: .now() + 1) == .timedOut && process.isRunning {
                    kill(process.processIdentifier, SIGKILL)
                }
                return "Command timed out. Check the service status before retrying."
            }
            guard capture || process.terminationStatus != 0 else { return nil }
            try output.seek(toOffset: 0)
            let data = try output.read(upToCount: 8192) ?? Data()
            if capture && data.isEmpty && process.terminationStatus == 0 { return "No local changes." }
            return data.isEmpty ? "Command exited with status \(process.terminationStatus)." : String(decoding: data, as: UTF8.self)
        } catch {
            return error.localizedDescription
        }
    }
}
