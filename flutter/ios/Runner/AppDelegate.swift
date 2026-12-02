import Flutter
import UIKit

@main
@objc class AppDelegate: FlutterAppDelegate, FlutterImplicitEngineDelegate {
  /// Books other apps handed over before Dart asked for them, and whether
  /// it has: then new ones go straight to it on "breader/open".
  private static var waiting: [String] = []
  private static var dartReady = false
  private static var channel: FlutterMethodChannel?

  override func application(
    _ application: UIApplication,
    didFinishLaunchingWithOptions launchOptions: [UIApplication.LaunchOptionsKey: Any]?
  ) -> Bool {
    return super.application(application, didFinishLaunchingWithOptions: launchOptions)
  }

  func didInitializeImplicitFlutterEngine(_ engineBridge: FlutterImplicitEngineBridge) {
    GeneratedPluginRegistrant.register(with: engineBridge.pluginRegistry)
    let channel = FlutterMethodChannel(
      name: "breader/open", binaryMessenger: engineBridge.applicationRegistrar.messenger())
    channel.setMethodCallHandler { call, result in
      guard call.method == "pending" else { return result(FlutterMethodNotImplemented) }
      AppDelegate.dartReady = true
      result(AppDelegate.waiting)
      AppDelegate.waiting = []
    }
    AppDelegate.channel = channel
  }

  /// Copies a file another app opened in B-Reader ("Open in…", Files, Mail)
  /// into the app's own folder, which stays readable, and passes it to Dart.
  static func receive(_ url: URL) {
    guard url.isFileURL else { return }
    let scoped = url.startAccessingSecurityScopedResource()
    defer { if scoped { url.stopAccessingSecurityScopedResource() } }
    let files = FileManager.default
    let folder = files.urls(for: .applicationSupportDirectory, in: .userDomainMask)[0]
      .appendingPathComponent("imported/opened-\(UUID().uuidString)", isDirectory: true)
    do {
      try files.createDirectory(at: folder, withIntermediateDirectories: true)
      let copy = folder.appendingPathComponent(url.lastPathComponent)
      try files.copyItem(at: url, to: copy)
      // The system's own copy in Documents/Inbox is no longer needed.
      if url.path.contains("/Documents/Inbox/") { try? files.removeItem(at: url) }
      if dartReady, let channel = channel {
        channel.invokeMethod("open", arguments: copy.path)
      } else {
        waiting.append(copy.path)
      }
    } catch {
      try? files.removeItem(at: folder)
      NSLog("B-Reader could not import %@: %@", url.lastPathComponent, "\(error)")
    }
  }
}
