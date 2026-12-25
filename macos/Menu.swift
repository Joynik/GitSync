import AppKit
import Darwin
import UserNotifications

private enum ServiceAction: Int, CaseIterable {
    case start, restart, stop

    var command: String { String(describing: self) }
    var title: String { "\(command.capitalized) Service" }
}

private enum MenuIcon: String, CaseIterable {
    case idle = "GitSync"
    case sync = "GitSync-sync"
    case pause = "GitSync-pause"
    case error = "GitSync-error"
}

@MainActor
final class Menu: NSObject, NSApplicationDelegate, UNUserNotificationCenterDelegate {
    private let status = NSStatusBar.system.statusItem(withLength: NSStatusItem.variableLength)
    private let center = UNUserNotificationCenter.current()
    private let snapshot: URL
    private let log: URL
    private let commands: URL
    private let config: URL
    private let formatter: DateFormatter = {
        let formatter = DateFormatter()
        formatter.dateStyle = .short
        formatter.timeStyle = .medium
        return formatter
    }()
    private let brew: URL?
    private let menuVersion = Bundle.main.object(forInfoDictionaryKey: "CFBundleShortVersionString") as? String
    private var serviceCommandRunning = false
    private lazy var icons: [MenuIcon: NSImage] = Dictionary(uniqueKeysWithValues: MenuIcon.allCases.compactMap { state in
        guard let url = Bundle.main.url(forResource: state.rawValue, withExtension: "png"),
              let image = NSImage(contentsOf: url) else { return nil }
        image.size = NSSize(width: 18, height: 18)
        image.isTemplate = true
        image.accessibilityDescription = "GitSync"
        return (state, image)
    })
    private var history = NotificationHistory()
    private var reader = SnapshotReader()
    private var reading = false
    private var state: ServiceState = .unavailable
    private var timer: Timer?
    private var notificationsAllowed = false

    init(snapshot: URL, log: URL, brew: URL?, commands: URL, config: URL) {
        self.commands = commands
        self.config = config
        self.snapshot = snapshot
        self.log = log
        self.brew = brew
    }

    func applicationDidFinishLaunching(_ notification: Notification) {
        if brew != nil, let identifier = Bundle.main.bundleIdentifier {
            let current = ProcessInfo.processInfo.processIdentifier
            for app in NSRunningApplication.runningApplications(withBundleIdentifier: identifier)
                where app.processIdentifier != current && app.bundleURL == Bundle.main.bundleURL
            {
                app.terminate()
            }
        }
        center.delegate = self
        render()
        center.requestAuthorization(options: [.alert, .sound]) { [weak self] allowed, _ in
            DispatchQueue.main.async {
                self?.notificationsAllowed = allowed
                self?.render()
            }
        }
        refresh()
        timer = Timer.scheduledTimer(timeInterval: 1, target: self, selector: #selector(refresh),
                                     userInfo: nil, repeats: true)
        timer?.tolerance = 0.2
    }

    func applicationWillTerminate(_ notification: Notification) {
        timer?.invalidate()
    }

    @objc private func refresh() {
        guard !reading else { return }
        reading = true
        DispatchQueue.global(qos: .utility).async { [weak self, snapshot, reader] in
            var next = reader
            let observed = next.read(snapshot)
            let cache = next
            DispatchQueue.main.async {
                guard let self else { return }
                self.reader = cache
                self.reading = false
                guard observed != self.state else { return }
                self.state = observed
                self.render()
            }
        }
    }

    private func render() {
        let service: ServiceSnapshot?
        switch state {
        case .running(let current):
            service = current
        case .stopped where brew == nil:
            NSApp.terminate(nil)
            return
        case .stopped, .unavailable:
            service = nil
        }
        let running = service != nil
        let repositories = service?.repositories ?? [:]
        let menu = NSMenu()
        menu.autoenablesItems = false
        let iconState: MenuIcon
        if state == .unavailable {
            iconState = .error
        } else if !running {
            iconState = .pause
        } else if repositories.values.contains(where: { $0.message != nil }) {
            iconState = .error
        } else if !repositories.isEmpty && repositories.values.allSatisfy({ $0.paused == true }) {
            iconState = .pause
        } else if repositories.values.contains(where: { $0.syncing == true }) {
            iconState = .sync
        } else {
            iconState = .idle
        }
        let icon = icons[iconState] ?? icons[.idle]
        status.button?.image = icon
        status.button?.title = icon == nil ? "GitSync" : ""
        let serviceVersion = service?.version
        let title = "GitSync " + (serviceVersion ?? menuVersion ?? "")
        let summary: String
        switch state {
        case .unavailable: summary = "Service status unavailable"
        case .stopped: summary = "Service is stopped"
        case .running: summary = repositories.isEmpty ? "Waiting for repositories" : "Service is running"
        }
        status.button?.toolTip = title + " · " + summary
        menu.addItem(withTitle: title, action: nil, keyEquivalent: "").isEnabled = false
        if let serviceVersion, let menuVersion, serviceVersion != menuVersion {
            menu.addItem(withTitle: "Menu \(menuVersion)", action: nil, keyEquivalent: "").isEnabled = false
        }
        menu.addItem(withTitle: summary, action: nil, keyEquivalent: "").isEnabled = false
        var current: [String: String] = [:]
        for (key, repo) in repositories.sorted(by: { $0.value.name < $1.value.name }) {
            if key == config.path {
                menu.addItem(withTitle: repo.message ?? "Configuration", action: #selector(openConfiguration), keyEquivalent: "").target = self
            } else {
                addRepository(repo, path: key, to: menu)
            }
            if notificationsAllowed, repo.notify, let problem = repo.message {
                current[key] = problem
            }
        }
        if state != .unavailable {
            for (key, problem) in history.changes(current) {
                guard let repo = repositories[key] else { continue }
                let content = UNMutableNotificationContent()
                content.title = "GitSync · \(repo.name)"
                content.body = "\(problem.prefix(150)) Open the error log for commands and next steps."
                center.add(UNNotificationRequest(identifier: key, content: content, trigger: nil))
            }
        }
        menu.addItem(.separator())
        if running && repositories.keys.contains(where: { $0 != config.path }) {
            addCommand("Sync All", .sync, to: menu)
            addCommand("Pause All", .pause, to: menu)
            addCommand("Resume All", .resume, to: menu)
            menu.addItem(.separator())
        }
        if brew != nil {
            for action in ServiceAction.allCases {
                let item = menu.addItem(withTitle: action.title, action: #selector(controlService), keyEquivalent: "")
                item.tag = action.rawValue
                item.target = self
                item.isEnabled = state != .unavailable && !serviceCommandRunning && (action == .start ? !running : running)
            }
            menu.addItem(.separator())
        }
        menu.addItem(withTitle: "Open Configuration", action: #selector(openConfiguration), keyEquivalent: "").target = self
        let open = menu.addItem(withTitle: "Open Error Log", action: #selector(openLog), keyEquivalent: "")
        open.target = self
        menu.addItem(.separator())
        let exit = menu.addItem(withTitle: "Exit", action: #selector(NSApplication.terminate(_:)), keyEquivalent: "q")
        exit.target = NSApp
        exit.toolTip = "Close the menu without stopping the sync service"
        status.menu = menu
    }

    private func timestamp(_ value: Int64) -> String {
        formatter.string(from: Date(timeIntervalSince1970: TimeInterval(value)))
    }

    private func addCommand(_ title: String, _ action: MenuRequest.Action, path: String? = nil,
                            enabled: Bool = true, to menu: NSMenu) {
        let item = menu.addItem(withTitle: title, action: #selector(sendRequest), keyEquivalent: "")
        item.target = self
        item.representedObject = MenuRequest(action: action, path: path)
        item.isEnabled = enabled
    }

    private func addRepository(_ repo: RepositoryStatus, path: String, to menu: NSMenu) {
        let last = repo.last_success.map(timestamp) ?? "Never synced"
        let paused = repo.paused == true
        let summary = repo.message ?? (paused ? "Paused" : repo.syncing == true ? "Synchronizing" : last)
        let item = menu.addItem(withTitle: "\(repo.name) · \(summary.prefix(85))", action: nil, keyEquivalent: "")
        item.toolTip = repo.message ?? path
        let actions = NSMenu()
        actions.autoenablesItems = false
        item.submenu = actions
        actions.addItem(withTitle: "Last successful sync · \(last)", action: nil, keyEquivalent: "").isEnabled = false
        actions.addItem(.separator())
        addCommand("Sync Now", .sync, path: path, enabled: !paused && repo.syncing != true, to: actions)
        addCommand(paused ? "Resume" : "Pause", paused ? .resume : .pause, path: path, to: actions)
        for (title, selector) in [("Open Folder", #selector(openFolder)), ("Show Changes", #selector(showChanges))] {
            let action = actions.addItem(withTitle: title, action: selector, keyEquivalent: "")
            action.representedObject = path
            action.target = self
        }
        let historyItem = actions.addItem(withTitle: "Recent Syncs", action: nil, keyEquivalent: "")
        let recent = NSMenu()
        historyItem.submenu = recent
        let entries = (repo.recent ?? []).prefix(10)
        historyItem.isEnabled = !entries.isEmpty
        for entry in entries {
            let changes = entry.changes
            let title = "\(timestamp(entry.time)) · \(entry.branch) · \(entry.result) · +\(changes.added) ~\(changes.modified) −\(changes.deleted)"
            let detail = recent.addItem(withTitle: title, action: nil, keyEquivalent: "")
            detail.toolTip = "\(entry.duration_ms) ms · ↓ \(entry.incoming) ↑ \(entry.outgoing) · Retry \(entry.retry)"
            detail.isEnabled = false
        }
    }

    @objc private func sendRequest(_ item: NSMenuItem) {
        guard let request = item.representedObject as? MenuRequest else { return }
        do { try request.send(to: commands) }
        catch { NSAlert(error: error).runModal() }
    }

    @objc private func openConfiguration() { NSWorkspace.shared.open(config) }

    @objc private func openFolder(_ item: NSMenuItem) {
        guard let path = item.representedObject as? String else { return }
        NSWorkspace.shared.selectFile(nil, inFileViewerRootedAtPath: path)
    }

    @objc private func showChanges(_ item: NSMenuItem) {
        guard let path = item.representedObject as? String else { return }
        DispatchQueue.global(qos: .userInitiated).async {
            let text = ServiceCommand.run(URL(fileURLWithPath: "/usr/bin/git"),
                ["--no-optional-locks", "-C", path, "status", "--short"], capture: true)
            DispatchQueue.main.async {
                let alert = NSAlert()
                alert.messageText = "Local Changes"
                alert.informativeText = String((text ?? "").prefix(1600))
                alert.runModal()
            }
        }
    }

    @objc private func controlService(_ item: NSMenuItem) {
        guard let brew, let action = ServiceAction(rawValue: item.tag), !serviceCommandRunning else { return }
        serviceCommandRunning = true
        render()
        DispatchQueue.global(qos: .userInitiated).async { [weak self] in
            let message = ServiceCommand.run(brew, ["services", action.command, "gitsync"])
            DispatchQueue.main.async {
                guard let self else { return }
                self.serviceCommandRunning = false
                self.render()
                self.refresh()
                if let message {
                    let alert = NSAlert()
                    alert.messageText = "Could not \(action.command) GitSync"
                    alert.informativeText = message
                    alert.runModal()
                }
            }
        }
    }

    @objc private func openLog() {
        NSWorkspace.shared.open(log)
    }

    // Async delegate methods avoid SDK-specific completion handler sendability.
    nonisolated func userNotificationCenter(
        _ center: UNUserNotificationCenter, willPresent notification: UNNotification
    ) async -> UNNotificationPresentationOptions {
        [.banner, .list]
    }

    nonisolated func userNotificationCenter(
        _ center: UNUserNotificationCenter, didReceive response: UNNotificationResponse
    ) async {
        await openLog()
    }
}

@main
enum MenuApplication {
    @MainActor
    static func main() {
        let arguments = CommandLine.arguments
        if arguments.count == 6 {
            let app = NSApplication.shared
            app.setActivationPolicy(.accessory)
            let delegate = Menu(
                snapshot: URL(fileURLWithPath: arguments[1]),
                log: URL(fileURLWithPath: arguments[2]),
                brew: arguments[3].isEmpty ? nil : URL(fileURLWithPath: arguments[3]),
                commands: URL(fileURLWithPath: arguments[4]),
                config: URL(fileURLWithPath: arguments[5])
            )
            app.delegate = delegate
            withExtendedLifetime(delegate) { app.run() }
        }
    }
}
