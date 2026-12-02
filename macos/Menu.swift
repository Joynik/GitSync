import AppKit
import Darwin
import UserNotifications

struct RepositoryStatus: Decodable {
    let name: String
    let message: String?
    let notify: Bool
}

final class Menu: NSObject, NSApplicationDelegate, UNUserNotificationCenterDelegate {
    private let status = NSStatusBar.system.statusItem(withLength: NSStatusItem.variableLength)
    private let center = UNUserNotificationCenter.current()
    private let snapshot: URL
    private let log: URL
    private let service: Int32
    private var previous: [String: String] = [:]
    private var timer: Timer?
    private var notificationsAllowed = false

    init(snapshot: URL, log: URL, service: Int32) {
        self.snapshot = snapshot
        self.log = log
        self.service = service
    }

    func applicationDidFinishLaunching(_ notification: Notification) {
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
        if kill(service, 0) != 0 && errno == ESRCH {
            NSApp.terminate(nil)
            return
        }
        let repositories = (try? JSONDecoder().decode(
            [String: RepositoryStatus].self, from: Data(contentsOf: snapshot)
        )) ?? [:]
        let menu = NSMenu()
        let hasErrors = repositories.values.contains { $0.message != nil }
        let icon = hasErrors ? "exclamationmark.circle" : "arrow.triangle.2.circlepath"
        status.button?.image = NSImage(systemSymbolName: icon, accessibilityDescription: "GitSync")
        status.button?.toolTip = "GitSync"
        if repositories.isEmpty {
            menu.addItem(withTitle: "Waiting for repositories", action: nil, keyEquivalent: "")
        }
        var current: [String: String] = [:]
        for (key, repo) in repositories.sorted(by: { $0.value.name < $1.value.name }) {
            let message = repo.message ?? "No issues"
            menu.addItem(withTitle: "\(repo.name) · \(message)", action: nil, keyEquivalent: "")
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
        let open = menu.addItem(withTitle: "Open Error Log", action: #selector(openLog), keyEquivalent: "")
        open.target = self
        status.menu = menu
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
if arguments.count == 4, let pid = Int32(arguments[3]), pid > 0 {
    let app = NSApplication.shared
    app.setActivationPolicy(.accessory)
    let delegate = Menu(
        snapshot: URL(fileURLWithPath: arguments[1]),
        log: URL(fileURLWithPath: arguments[2]), service: pid
    )
    app.delegate = delegate
    withExtendedLifetime(delegate) { app.run() }
}
