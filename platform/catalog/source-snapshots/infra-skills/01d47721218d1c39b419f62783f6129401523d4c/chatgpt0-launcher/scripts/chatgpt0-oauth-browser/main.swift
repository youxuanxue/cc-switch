import Cocoa

final class OAuthBrowserDelegate: NSObject, NSApplicationDelegate {
    private let helperPath: String

    override init() {
        helperPath = NSHomeDirectory() + "/.local/bin/chatgpt0-oauth-open"
        super.init()
    }

    func application(_ application: NSApplication, open urls: [URL]) {
        forward(urls: urls)
    }

    func applicationDidFinishLaunching(_ notification: Notification) {
        let args = CommandLine.arguments.dropFirst().filter { $0.contains("://") }
        if !args.isEmpty {
            forward(urlStrings: Array(args))
        } else if NSApplication.shared.isActive {
            // Launched with no URL (e.g. user double-clicked the app) — nothing to do.
            NSApp.terminate(nil)
        }
    }

    private func forward(urls: [URL]) {
        forward(urlStrings: urls.map(\.absoluteString))
    }

    private func forward(urlStrings: [String]) {
        guard !urlStrings.isEmpty else {
            NSApp.terminate(nil)
            return
        }
        let task = Process()
        task.executableURL = URL(fileURLWithPath: helperPath)
        task.arguments = urlStrings
        do {
            try task.run()
            task.waitUntilExit()
        } catch {
            fputs("ChatGPT OAuth Browser: failed to exec helper: \(error)\n", stderr)
        }
        NSApp.terminate(nil)
    }
}

let app = NSApplication.shared
let delegate = OAuthBrowserDelegate()
app.delegate = delegate
app.setActivationPolicy(.accessory)
app.run()
