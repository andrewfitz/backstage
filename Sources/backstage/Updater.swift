import Foundation
import AppKit

// In-app updates for Backstage.app (Sparkle). The framework sits in the app's Frameworks and is
// loaded by the daemon only: the backstage binary doesn't link it, so the command-line tool
// (often run through a symlink in PATH) never needs it. The feed and its signing key are in the
// app's Info.plist (SUFeedURL, SUPublicEDKey); Sparkle checks once a day by itself.
final class Updater {
    private let controller: NSObject

    /// Nil outside Backstage.app, outside the default home, or without the framework.
    init?() {
        guard let app = AppMode.bundleURL, Paths.isDefaultHome,
              let bundle = Bundle(url: app.appendingPathComponent("Contents/Frameworks/Sparkle.framework")), bundle.load(),
              let cls = NSClassFromString("SPUStandardUpdaterController"),
              let allocated = (cls as AnyObject).perform(NSSelectorFromString("alloc"))?.takeUnretainedValue() else { return nil }
        // initWithStartingUpdater:updaterDelegate:userDriverDelegate:
        let selector = NSSelectorFromString("initWithStartingUpdater:updaterDelegate:userDriverDelegate:")
        typealias Initializer = @convention(c) (AnyObject, Selector, Bool, AnyObject?, AnyObject?) -> AnyObject?
        guard let imp = class_getMethodImplementation(cls, selector),
              let made = unsafeBitCast(imp, to: Initializer.self)(allocated, selector, true, nil, nil) as? NSObject else { return nil }
        controller = made
    }

    /// The menu's Check for Updates….
    func checkForUpdates() {
        _ = controller.perform(NSSelectorFromString("checkForUpdates:"), with: nil)
    }
}
