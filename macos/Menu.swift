import AppKit
import Darwin
import UserNotifications

struct RepositoryStatus: Decodable {
    let name: String
    let message: String?
    let notify: Bool
    let syncing: Bool?
}

struct ServiceSnapshot: Decodable {
    let pid: Int32
    let repositories: [String: RepositoryStatus]
}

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

final class Menu: NSObject, NSApplicationDelegate, UNUserNotificationCenterDelegate {
    private let status = NSStatusBar.system.statusItem(withLength: NSStatusItem.variableLength)
    private let center = UNUserNotificationCenter.current()
    private let snapshot: URL
    private let log: URL
    private let brew: URL?
    private var serviceCommandRunning = false
    private lazy var icons: [MenuIcon: NSImage] = Dictionary(uniqueKeysWithValues: MenuIcon.allCases.compactMap { state in
        guard let url = Bundle.main.url(forResource: state.rawValue, withExtension: "png"),
              let image = NSImage(contentsOf: url) else { return nil }
        image.size = NSSize(width: 18, height: 18)
        image.isTemplate = true
        image.accessibilityDescription = "GitSync"
        return (state, image)
    })
    private var previous: [String: String] = [:]
    private var timer: Timer?
    private var notificationsAllowed = false

    init(snapshot: URL, log: URL, brew: URL?) {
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
        center.requestAuthorization(options: [.alert, .sound]) { [weak self] allowed, _ in
            DispatchQueue.main.async {
                self?.notificationsAllowed = allowed
                self?.update()
            }
        }
        update()
        timer = Timer.scheduledTimer(withTimeInterval: 1, repeats: true) { [weak self] _ in
            self?.update()
        }
    }

    private func update() {
        let state = try? JSONDecoder().decode(ServiceSnapshot.self, from: Data(contentsOf: snapshot))
        let running = state.map { $0.pid > 0 && (kill($0.pid, 0) == 0 || errno == EPERM) } ?? false
        if !running && brew == nil {
            NSApp.terminate(nil)
            return
        }
        let repositories = running ? (state?.repositories ?? [:]) : [:]
        let menu = NSMenu()
        menu.autoenablesItems = false
        let iconState: MenuIcon
        if !running {
            iconState = .pause
        } else if repositories.values.contains(where: { $0.message != nil }) {
            iconState = .error
        } else if repositories.values.contains(where: { $0.syncing == true }) {
            iconState = .sync
        } else {
            iconState = .idle
        }
        let icon = icons[iconState] ?? icons[.idle]
        status.button?.image = icon
        status.button?.title = icon == nil ? "GitSync" : ""
        status.button?.toolTip = running ? "GitSync is running" : "GitSync is stopped"
        let summary = running ? (repositories.isEmpty ? "Waiting for repositories" : "Service is running") : "Service is stopped"
        menu.addItem(withTitle: summary, action: nil, keyEquivalent: "").isEnabled = false
        var current: [String: String] = [:]
        for (key, repo) in repositories.sorted(by: { $0.value.name < $1.value.name }) {
            let message = repo.message ?? (repo.syncing == true ? "Synchronizing" : "No issues")
            menu.addItem(withTitle: "\(repo.name) · \(message)", action: nil, keyEquivalent: "").isEnabled = false
            if notificationsAllowed, repo.notify, let problem = repo.message {
                current[key] = problem
                if previous[key] == nil {
                    let content = UNMutableNotificationContent()
                    content.title = "GitSync · \(repo.name)"
                    content.body = "\(problem.prefix(150)) Open the error log for commands and next steps."
                    center.add(UNNotificationRequest(identifier: key, content: content, trigger: nil))
                }
            }
        }
        previous = current
        menu.addItem(.separator())
        if brew != nil {
            for action in ServiceAction.allCases {
                let item = menu.addItem(withTitle: action.title, action: #selector(controlService), keyEquivalent: "")
                item.tag = action.rawValue
                item.target = self
                item.isEnabled = !serviceCommandRunning && (action == .start ? !running : running)
            }
            menu.addItem(.separator())
        }
        let open = menu.addItem(withTitle: "Open Error Log", action: #selector(openLog), keyEquivalent: "")
        open.target = self
        status.menu = menu
    }

    @objc private func controlService(_ item: NSMenuItem) {
        guard let brew, let action = ServiceAction(rawValue: item.tag), !serviceCommandRunning else { return }
        serviceCommandRunning = true
        update()
        DispatchQueue.global(qos: .userInitiated).async {
            let process = Process()
            process.executableURL = brew
            process.arguments = ["services", action.command, "gitsync"]
            let output = Pipe()
            process.standardOutput = output
            process.standardError = output
            var failure: String?
            do {
                try process.run()
                let data = output.fileHandleForReading.readDataToEndOfFile()
                process.waitUntilExit()
                if process.terminationStatus != 0 {
                    failure = String(decoding: data, as: UTF8.self)
                }
            } catch {
                failure = error.localizedDescription
            }
            let message = failure
            DispatchQueue.main.async {
                self.serviceCommandRunning = false
                self.update()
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

    func userNotificationCenter(
        _ center: UNUserNotificationCenter, willPresent notification: UNNotification,
        withCompletionHandler completionHandler: @escaping (UNNotificationPresentationOptions) -> Void
    ) {
        completionHandler([.banner, .list])
    }

    func userNotificationCenter(
        _ center: UNUserNotificationCenter, didReceive response: UNNotificationResponse,
        withCompletionHandler completionHandler: @escaping () -> Void
    ) {
        DispatchQueue.main.async { self.openLog(); completionHandler() }
    }
}

let arguments = CommandLine.arguments
if arguments.count == 3 || arguments.count == 4 {
    let app = NSApplication.shared
    app.setActivationPolicy(.accessory)
    let delegate = Menu(
        snapshot: URL(fileURLWithPath: arguments[1]),
        log: URL(fileURLWithPath: arguments[2]),
        brew: arguments.count == 4 && !arguments[3].isEmpty ? URL(fileURLWithPath: arguments[3]) : nil
    )
    app.delegate = delegate
    withExtendedLifetime(delegate) { app.run() }
}
