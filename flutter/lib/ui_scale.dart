import 'dart:math' as math;

import 'package:flutter/material.dart';
import 'package:flutter/services.dart';

import 'bridge.dart';

/// Whole-app zoom in percent: Settings → UI scale, Ctrl+= / Ctrl+- / Ctrl+0
/// (the same steps and keys as brenTV).
final uiScale = ValueNotifier<int>(100);
const uiScaleSteps = [75, 90, 100, 110, 125, 150, 175, 200];

Future<void> loadUiScale() async {
  final saved = int.tryParse(await getSetting('ui_scale') ?? '');
  uiScale.value = uiScaleSteps.contains(saved) ? saved! : 100;
}

Future<void> setUiScale(int percent) async {
  uiScale.value = percent;
  await setSetting('ui_scale', '$percent');
}

/// The next larger (1) or smaller (-1) step from the current scale.
Future<void> stepUiScale(int step) async {
  final next = step > 0
      ? uiScaleSteps.where((s) => s > uiScale.value).firstOrNull
      : uiScaleSteps.where((s) => s < uiScale.value).lastOrNull;
  if (next != null) await setUiScale(next);
}

/// Ctrl+= / Ctrl+- / Ctrl+0 anywhere in the app. Pages and readers leave
/// keys with Ctrl or Alt to this.
final uiScaleShortcuts = <ShortcutActivator, VoidCallback>{
  for (final shift in [false, true])
    SingleActivator(
      LogicalKeyboardKey.equal,
      control: true,
      shift: shift,
    ): () =>
        stepUiScale(1),
  const SingleActivator(LogicalKeyboardKey.numpadAdd, control: true): () =>
      stepUiScale(1),
  const SingleActivator(LogicalKeyboardKey.minus, control: true): () =>
      stepUiScale(-1),
  const SingleActivator(LogicalKeyboardKey.numpadSubtract, control: true): () =>
      stepUiScale(-1),
  const SingleActivator(LogicalKeyboardKey.digit0, control: true): () =>
      setUiScale(100),
};

/// Whether a key press carries Ctrl, Alt or Super: such combinations belong
/// to the app (UI scale) or the desktop, not to single-key shortcuts.
bool get modifierHeld {
  final keys = HardwareKeyboard.instance;
  return keys.isControlPressed || keys.isAltPressed || keys.isMetaPressed;
}

/// Lays the app out on a smaller (or larger) canvas and scales it to the
/// window, so text, icons and spacing all grow together.
class UiScaled extends StatelessWidget {
  final Widget child;
  const UiScaled({super.key, required this.child});

  @override
  Widget build(BuildContext context) => ValueListenableBuilder(
    valueListenable: uiScale,
    builder: (context, percent, child) {
      final mq = MediaQuery.of(context);
      // Never lays out narrower than 280 px (Material's minimum dialog
      // width), so a large scale can't make a phone screen unusable.
      final scale = math.min(
        percent / 100,
        math.max(1.0, mq.size.shortestSide / 280),
      );
      // Always the same wrappers, so a scale change keeps every page and
      // open reader as it is.
      return FittedBox(
        alignment: Alignment.topLeft,
        child: SizedBox.fromSize(
          size: mq.size / scale,
          child: MediaQuery(
            data: mq.copyWith(
              size: mq.size / scale,
              devicePixelRatio: mq.devicePixelRatio * scale,
              padding: mq.padding / scale,
              viewPadding: mq.viewPadding / scale,
              viewInsets: mq.viewInsets / scale,
            ),
            child: child!,
          ),
        ),
      );
    },
    child: child,
  );
}
