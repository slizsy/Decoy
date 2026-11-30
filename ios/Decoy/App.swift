import UIKit
import WebKit
import UniformTypeIdentifiers

@main
final class AppDelegate: UIResponder, UIApplicationDelegate {
    var window: UIWindow?

    func application(_ application: UIApplication,
                     didFinishLaunchingWithOptions launchOptions: [UIApplication.LaunchOptionsKey: Any]?) -> Bool {
        IdeviceLogTail.shared.start()
        Log.info("starting up (iOS \(UIDevice.current.systemVersion))")
        let window = UIWindow(frame: UIScreen.main.bounds)
        window.rootViewController = WebHost()
        window.makeKeyAndVisible()
        self.window = window
        return true
    }

    func applicationWillTerminate(_ application: UIApplication) {
        // hand the real GPS back if the app is closed while spoofing
        Phone.shared.queue.sync { try? Phone.shared.clear() }
    }
}

/// Hosts Decoy's existing web UI (the same web/ folder the desktop app uses)
/// and answers its bridge calls through Api.
final class WebHost: UIViewController, WKUIDelegate, UIDocumentPickerDelegate {
    private var webView: WKWebView!
    private let api = Api()
    private var pickCompletion: ((URL?) -> Void)?

    override func loadView() {
        let config = WKWebViewConfiguration()
        let content = config.userContentController
        content.addScriptMessageHandler(BridgeHandler(api: api), contentWorld: .page, name: "decoy")
        content.addUserScript(WKUserScript(
            source: "document.documentElement.classList.add('ios');",
            injectionTime: .atDocumentStart, forMainFrameOnly: true))

        webView = WKWebView(frame: .zero, configuration: config)
        webView.uiDelegate = self
        webView.isOpaque = false
        webView.backgroundColor = UIColor(red: 0.055, green: 0.067, blue: 0.086, alpha: 1)
        webView.scrollView.isScrollEnabled = false
        webView.scrollView.contentInsetAdjustmentBehavior = .never
        webView.isInspectable = true   // lets Safari's Web Inspector attach for debugging
        view = webView
        api.host = self
    }

    override func viewDidLoad() {
        super.viewDidLoad()
        guard let index = Bundle.main.url(forResource: "index", withExtension: "html", subdirectory: "web") else {
            Log.error("web/index.html is missing from the app bundle")
            return
        }
        webView.loadFileURL(index, allowingReadAccessTo: index.deletingLastPathComponent())
    }

    override var preferredStatusBarStyle: UIStatusBarStyle { .lightContent }

    func evaluate(_ js: String) {
        webView.evaluateJavaScript(js, completionHandler: nil)
    }

    // MARK: pairing file picker

    func pickPairingFile(_ done: @escaping (URL?) -> Void) {
        var types: [UTType] = [.propertyList, .xmlPropertyList, .data]
        for ext in ["mobiledevicepairing", "mobiledevicepair", "plist"] {
            if let t = UTType(filenameExtension: ext) { types.insert(t, at: 0) }
        }
        let picker = UIDocumentPickerViewController(forOpeningContentTypes: types, asCopy: true)
        picker.delegate = self
        pickCompletion = done
        present(picker, animated: true)
    }

    func documentPicker(_ controller: UIDocumentPickerViewController, didPickDocumentsAt urls: [URL]) {
        pickCompletion?(urls.first); pickCompletion = nil
    }

    func documentPickerWasCancelled(_ controller: UIDocumentPickerViewController) {
        pickCompletion?(nil); pickCompletion = nil
    }

    // MARK: alert / confirm / prompt (app.js uses prompt() to name spots)

    func webView(_ webView: WKWebView, runJavaScriptAlertPanelWithMessage message: String,
                 initiatedByFrame frame: WKFrameInfo, completionHandler: @escaping () -> Void) {
        let a = UIAlertController(title: nil, message: message, preferredStyle: .alert)
        a.addAction(UIAlertAction(title: "OK", style: .default) { _ in completionHandler() })
        present(a, animated: true)
    }

    func webView(_ webView: WKWebView, runJavaScriptConfirmPanelWithMessage message: String,
                 initiatedByFrame frame: WKFrameInfo, completionHandler: @escaping (Bool) -> Void) {
        let a = UIAlertController(title: nil, message: message, preferredStyle: .alert)
        a.addAction(UIAlertAction(title: "Cancel", style: .cancel) { _ in completionHandler(false) })
        a.addAction(UIAlertAction(title: "OK", style: .default) { _ in completionHandler(true) })
        present(a, animated: true)
    }

    func webView(_ webView: WKWebView, runJavaScriptTextInputPanelWithPrompt prompt: String,
                 defaultText: String?, initiatedByFrame frame: WKFrameInfo,
                 completionHandler: @escaping (String?) -> Void) {
        let a = UIAlertController(title: prompt, message: nil, preferredStyle: .alert)
        a.addTextField { $0.text = defaultText; $0.clearButtonMode = .always }
        a.addAction(UIAlertAction(title: "Cancel", style: .cancel) { _ in completionHandler(nil) })
        a.addAction(UIAlertAction(title: "Save", style: .default) { _ in completionHandler(a.textFields?.first?.text) })
        present(a, animated: true)
    }
}

/// window.webkit.messageHandlers.decoy.postMessage({name, args}) -> Promise.
/// Separate object so the web view's content controller doesn't retain WebHost.
private final class BridgeHandler: NSObject, WKScriptMessageHandlerWithReply {
    private let api: Api
    init(api: Api) { self.api = api }

    func userContentController(_ controller: WKUserContentController, didReceive message: WKScriptMessage,
                               replyHandler: @escaping (Any?, String?) -> Void) {
        guard let body = message.body as? [String: Any], let name = body["name"] as? String else {
            replyHandler(nil, "bad bridge message")
            return
        }
        api.call(name, body["args"] as? [Any] ?? []) { result in
            DispatchQueue.main.async { replyHandler(result ?? NSNull(), nil) }
        }
    }
}
