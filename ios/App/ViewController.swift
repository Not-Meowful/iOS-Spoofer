import UIKit
import WebKit
import UniformTypeIdentifiers

class ViewController: UIViewController, WKScriptMessageHandler, UIDocumentPickerDelegate {
    private var webView: WKWebView!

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
            let ptr = rs_get_status()
            let status = ptr != nil ? String(cString: ptr!) : "Idle • Tap map"
            rs_free_string(ptr)
            sendText("onStatusUpdate", status)

        case "teleport":
            guard let lat = body["lat"] as? Double,
                  let lon = body["lon"] as? Double else { return }
            let jitter = body["jitter"] as? Bool ?? true
            let host = body["host"] as? String ?? "10.7.0.1"
            let path = FileManager.default.fileExists(atPath: savedPairingURL.path) ? savedPairingURL.path : ""

            DispatchQueue.global(qos: .userInitiated).async {
                let resPtr = rs_set_location(path, host, lat, lon, jitter)
                let res = resPtr != nil ? String(cString: resPtr!) : "ERR: Unknown error"
                rs_free_string(resPtr)
                DispatchQueue.main.async {
                    self.sendText("onTeleportResult", res)
                }
            }

        case "clear":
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
            sendText("onTeleportResult", "ERR: Failed to save pairing file")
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
