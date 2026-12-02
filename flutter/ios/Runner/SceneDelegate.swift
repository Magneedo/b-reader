import Flutter
import UIKit

class SceneDelegate: FlutterSceneDelegate {
  // Files opened in B-Reader from other apps: at launch, and while running.
  // Info.plist turns off Flutter's deep links, so the router never sees them.
  override func scene(
    _ scene: UIScene, willConnectTo session: UISceneSession,
    options connectionOptions: UIScene.ConnectionOptions
  ) {
    super.scene(scene, willConnectTo: session, options: connectionOptions)
    for context in connectionOptions.urlContexts { AppDelegate.receive(context.url) }
  }

  override func scene(_ scene: UIScene, openURLContexts URLContexts: Set<UIOpenURLContext>) {
    super.scene(scene, openURLContexts: URLContexts)
    for context in URLContexts { AppDelegate.receive(context.url) }
  }
}
