import UIKit
import WebKit
import UniformTypeIdentifiers
import Network

class ViewController: UIViewController, WKScriptMessageHandler, UIDocumentPickerDelegate {
    private var webView: WKWebView!
    private var probeConnection: NWConnection?
    private var probeFallback: DispatchWorkItem?
    private var localNetBrowser: NWBrowser?
    private var didTriggerLocalNetPrompt = false
    private var swiftStatus: String?

    private var savedPairingURL: URL {
        let docs = FileManager.default.urls(for: .documentDirectory, in: .userDomainMask)[0]
        return docs.appendingPathComponent("pairing.plist")
    }

    override func viewDidLoad() {
        super.viewDidLoad()
        view.backgroundColor = .black

        let config = WKWebViewConfiguration()
        config.userContentController.add(self, name: "bridge")

        webView = WKWebView(frame: view.bounds, configuration: config)
        webView.autoresizingMask = [.flexibleWidth, .flexibleHeight]
        webView.scrollView.isScrollEnabled = false
        view.addSubview(webView)

        if let htmlURL = Bundle.main.url(forResource: "index", withExtension: "html") {
            webView.loadFileURL(htmlURL, allowingReadAccessTo: htmlURL.deletingLastPathComponent())
        }
    }

    override func viewDidAppear(_ animated: Bool) {
        super.viewDidAppear(animated)
        triggerLocalNetworkPrompt()
    }

    private func triggerLocalNetworkPrompt() {
        guard !didTriggerLocalNetPrompt else { return }
        didTriggerLocalNetPrompt = true

        let params = NWParameters()
        params.includePeerToPeer = true
        let browser = NWBrowser(for: .bonjour(type: "_gpsspoofer._tcp", domain: nil), using: params)
        browser.stateUpdateHandler = { [weak self] state in
            if case .ready = state {
                DispatchQueue.main.asyncAfter(deadline: .now() + 2.0) {
                    self?.localNetBrowser?.cancel()
                    self?.localNetBrowser = nil
                }
            }
        }
        browser.start(queue: .main)
        localNetBrowser = browser
    }

    private func cancelProbe() {
        probeFallback?.cancel()
        probeFallback = nil
        probeConnection?.stateUpdateHandler = nil
        probeConnection?.cancel()
        probeConnection = nil
    }

    private func startRust(path: String, host: String, lat: Double, lon: Double, jitter: Bool) {
        DispatchQueue.global(qos: .userInitiated).asyncAfter(deadline: .now() + 0.15) {
            let resPtr = rs_set_location(path, host, lat, lon, jitter)
            let res = resPtr != nil ? String(cString: resPtr!) : "ERR: Unknown error"
            rs_free_string(resPtr)
            DispatchQueue.main.async {
                self.swiftStatus = nil
                self.sendText("onTeleportResult", res)
            }
        }
    }

    func userContentController(_ userContentController: WKUserContentController, didReceive message: WKScriptMessage) {
        guard let body = message.body as? [String: Any],
              let action = body["action"] as? String else { return }

        switch action {
        case "checkPairing":
            let exists = FileManager.default.fileExists(atPath: savedPairingURL.path)
            evalJS("window.onPairingUpdate(\(exists))")

        case "pickPairing":
            let picker = UIDocumentPickerViewController(forOpeningContentTypes: [.item], asCopy: true)
            picker.delegate = self
            present(picker, animated: true)

        case "getStatus":
            if let override = swiftStatus {
                sendText("onStatusUpdate", override)
                return
            }
            let ptr = rs_get_status()
            let status = ptr != nil ? String(cString: ptr!) : "Idle • Tap map"
            rs_free_string(ptr)
            sendText("onStatusUpdate", status)

        case "teleport":
            guard let lat = body["lat"] as? Double,
                  let lon = body["lon"] as? Double else { return }
            let jitter = body["jitter"] as? Bool ?? true
            let rawHost = (body["host"] as? String ?? "").trimmingCharacters(in: .whitespacesAndNewlines)
            let host = rawHost.isEmpty ? "10.7.0.1" : rawHost
            let path = FileManager.default.fileExists(atPath: savedPairingURL.path) ? savedPairingURL.path : ""

            guard !path.isEmpty else {
                swiftStatus = "ERR: Import your pairing file in Settings first!"
                sendText("onTeleportResult", swiftStatus!)
                return
            }

            cancelProbe()
            swiftStatus = "NW probe \(host):62078..."
            sendText("onTeleportResult", swiftStatus!)

            let conn = NWConnection(
                host: NWEndpoint.Host(host),
                port: NWEndpoint.Port(rawValue: 62078)!,
                using: .tcp
            )
            probeConnection = conn

            let fallback = DispatchWorkItem { [weak self] in
                guard let self = self, self.probeConnection === conn else { return }
                self.cancelProbe()
                self.swiftStatus = "NW stalled • Trying Rust..."
                self.sendText("onTeleportResult", self.swiftStatus!)
                self.startRust(path: path, host: host, lat: lat, lon: lon, jitter: jitter)
            }
            probeFallback = fallback
            DispatchQueue.main.asyncAfter(deadline: .now() + 3.0, execute: fallback)

            conn.stateUpdateHandler = { [weak self] state in
                guard let self = self, self.probeConnection === conn else { return }
                switch state {
                case .ready:
                    self.cancelProbe()
                    self.swiftStatus = "NW OK • Starting Rust..."
                    self.sendText("onTeleportResult", self.swiftStatus!)
                    self.startRust(path: path, host: host, lat: lat, lon: lon, jitter: jitter)

                case .waiting(let error):
                    let ifaces = conn.currentPath?.availableInterfaces.map { $0.name }.joined(separator: ",") ?? "none"
                    let reason = conn.currentPath.map { String(describing: $0.unsatisfiedReason) } ?? "unknown"
                    self.swiftStatus = "ERR: NW waiting \(host):62078 — \(error) [\(reason)] if=[\(ifaces)]"
                    self.sendText("onTeleportResult", self.swiftStatus!)

                case .failed(let error):
                    self.cancelProbe()
                    self.swiftStatus = "ERR: NW failed \(host):62078 — \(error) (trying Rust...)"
                    self.sendText("onTeleportResult", self.swiftStatus!)
                    self.startRust(path: path, host: host, lat: lat, lon: lon, jitter: jitter)

                case .cancelled:
                    break

                default:
                    break
                }
            }
            conn.start(queue: .main)

        case "clear":
            cancelProbe()
            swiftStatus = nil
            DispatchQueue.global(qos: .userInitiated).async {
                rs_clear_location()
                DispatchQueue.main.async {
                    self.sendText("onTeleportResult", "Clearing GPS...")
                }
            }

        default:
            break
        }
    }

    func documentPicker(_ controller: UIDocumentPickerViewController, didPickDocumentsAt urls: [URL]) {
        guard let picked = urls.first else { return }
        do {
            if FileManager.default.fileExists(atPath: savedPairingURL.path) {
                try FileManager.default.removeItem(at: savedPairingURL)
            }
            try FileManager.default.copyItem(at: picked, to: savedPairingURL)
            evalJS("window.onPairingUpdate(true)")
        } catch {
            swiftStatus = "ERR: Failed to save pairing file"
            sendText("onTeleportResult", swiftStatus!)
        }
    }

    private func sendText(_ fnName: String, _ text: String) {
        guard let data = try? JSONSerialization.data(withJSONObject: [text], options: []),
              let json = String(data: data, encoding: .utf8) else { return }
        evalJS("window.\(fnName)(\(json)[0])")
    }

    private func evalJS(_ js: String) {
        webView.evaluateJavaScript(js, completionHandler: nil)
    }
}
