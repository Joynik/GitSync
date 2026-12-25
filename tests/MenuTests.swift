import Darwin
import Foundation

@main
struct MenuTests {
    static func main() throws {
        let url = URL(fileURLWithPath: "status.json")
        var reader = SnapshotReader()
        precondition(reader.read(url) == .unavailable)
        var info = proc_bsdinfo()
        let size = Int32(MemoryLayout<proc_bsdinfo>.size)
        precondition(proc_pidinfo(getpid(), PROC_PIDTBSDINFO, 0, &info, size) == size)
        func publish(_ start: String) throws {
            let payload: [String: Any] = [
                "pid": getpid(), "process_start": start, "version": "1.2.3", "repositories": [:]
            ]
            try JSONSerialization.data(withJSONObject: payload).write(to: url, options: .atomic)
        }
        let start = "\(info.pbi_start_tvsec):\(info.pbi_start_tvusec)"
        try publish(start)
        let active = reader.read(url)
        guard case let .running(status) = active else { fatalError("missing running service") }
        precondition(status.version == "1.2.3")
        precondition(reader.read(url) == active)
        try Data("{".utf8).write(to: url, options: .atomic)
        precondition(reader.read(url) == .unavailable)
        try publish(start)
        precondition(reader.read(url) == active)
        try publish("0:0")
        precondition(reader.read(url) == .stopped)

        var history = NotificationHistory()
        precondition(history.changes(["repo": "auth"]) == ["repo": "auth"])
        precondition(history.changes(["repo": "auth"]).isEmpty)
        precondition(history.changes(["repo": "conflict"]) == ["repo": "conflict"])
        precondition(history.changes([:]).isEmpty)
        precondition(history.changes(["repo": "conflict"]) == ["repo": "conflict"])

        let record = #"{"name":"Notes","notify":false,"syncing":false,"paused":true,"last_success":10,"recent":[{"branch":"main","duration_ms":33,"result":"ok","time":10,"retry":0,"incoming":1,"outgoing":0,"changes":{"added":1,"modified":0,"deleted":0}}]}"#
        let repo = try JSONDecoder().decode(RepositoryStatus.self, from: Data(record.utf8))
        precondition(repo.last_success == 10 && repo.paused == true)
        precondition(repo.recent?.first?.incoming == 1)
        let queue = url.deletingLastPathComponent().appendingPathComponent("requests")
        try FileManager.default.createDirectory(at: queue, withIntermediateDirectories: false)
        try MenuRequest(action: .pause, path: "/notes").send(to: queue)
        let files = try FileManager.default.contentsOfDirectory(at: queue, includingPropertiesForKeys: nil)
        precondition(files.count == 1)
        let request = try JSONDecoder().decode(MenuRequest.self, from: Data(contentsOf: files[0]))
        precondition(request.action == .pause && request.path == "/notes")

        let shell = URL(fileURLWithPath: "/bin/sh")
        precondition(ServiceCommand.run(shell, ["-c", "exit 0"]) == nil)
        let failure = ServiceCommand.run(shell, ["-c", "echo broken >&2; exit 1"])
        precondition(failure?.contains("broken") == true)
        let before = DispatchTime.now()
        let timeout = ServiceCommand.run(URL(fileURLWithPath: "/bin/sleep"), ["8"], timeout: 0.1)
        precondition(timeout?.contains("timed out") == true)
        precondition(DispatchTime.now() < before + 4)
    }
}
