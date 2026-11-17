import 'dart:io' show Platform;

import 'package:flutter/material.dart';

/// A phone has no keyboard or pointer resting on anything, so nothing is
/// shown as focused there; a tap still flashes what was touched.
bool get showsFocus => !Platform.isIOS;

// dwl's palette, as in brendwl, the bar, foot and mako.
const paletteBackground = Color(0xff222222);
const paletteLine = Color(0xff444444);
const paletteAccent = Color(0xff005577);
const paletteText = Color(0xffeeeeee);
const paletteDim = Color(0xffbbbbbb);
const paletteUrgent = Color(0xffff0000);

/// dwl's border width; tiles, fields, dialogs and focus outlines use it.
const borderWidth = 3.0;

final squareCorners = ValueNotifier(false);

/// Keeps each surface's existing radius in Rounded mode.
BorderRadius cornerRadius(BuildContext context, [double rounded = 12]) {
  final shape = Theme.of(context).cardTheme.shape;
  return shape is RoundedRectangleBorder &&
          shape.borderRadius == BorderRadius.zero
      ? BorderRadius.zero
      : BorderRadius.circular(rounded);
}

/// Flat #222222 surfaces with #444444 borders; focused or selected things
/// are #005577, like dwl's focused window and the bar's selected tag.
ThemeData dwlTheme({
  required bool showFocusOutline,
  bool squareCorners = false,
}) {
  final radius = squareCorners ? BorderRadius.zero : BorderRadius.circular(12);
  const square = RoundedRectangleBorder();
  final buttonShape = squareCorners
      ? const WidgetStatePropertyAll(square)
      : null;
  // A #005577 ring, or a white one on things that are already #005577.
  BorderSide? ring(Set<WidgetState> states, {bool filled = false}) =>
      states.contains(WidgetState.focused) && showFocusOutline && showsFocus
      ? BorderSide(
          color: filled || states.contains(WidgetState.selected)
              ? paletteText
              : paletteAccent,
          width: borderWidth,
        )
      : null;
  final frame = RoundedRectangleBorder(
    borderRadius: radius,
    side: const BorderSide(color: paletteLine, width: borderWidth),
  );
  Color label(Set<WidgetState> states) => states.contains(WidgetState.error)
      ? paletteUrgent
      : states.contains(WidgetState.focused)
      ? paletteText
      : paletteDim;
  final field = OutlineInputBorder(
    borderRadius: radius,
    borderSide: const BorderSide(color: paletteLine, width: borderWidth),
  );
  return ThemeData(
    useMaterial3: true,
    // A focused tile or list row turns #005577, like the bar's selected title.
    focusColor: showsFocus ? paletteAccent : Colors.transparent,
    colorScheme: const ColorScheme.dark(
      primary: paletteAccent,
      onPrimary: paletteText,
      primaryContainer: paletteAccent,
      onPrimaryContainer: paletteText,
      secondary: paletteAccent,
      onSecondary: paletteText,
      secondaryContainer: paletteAccent,
      onSecondaryContainer: paletteText,
      tertiary: paletteAccent,
      onTertiary: paletteText,
      error: paletteUrgent,
      onError: paletteText,
      surface: paletteBackground,
      onSurface: paletteText,
      onSurfaceVariant: paletteDim,
      surfaceDim: paletteBackground,
      surfaceBright: paletteBackground,
      surfaceContainerLowest: paletteBackground,
      surfaceContainerLow: paletteBackground,
      surfaceContainer: paletteBackground,
      surfaceContainerHigh: paletteBackground,
      surfaceContainerHighest: paletteBackground,
      outline: paletteLine,
      outlineVariant: paletteLine,
      inverseSurface: paletteText,
      onInverseSurface: paletteBackground,
      inversePrimary: paletteAccent,
      surfaceTint: Colors.transparent,
    ),
    cardTheme: CardThemeData(elevation: 0, shape: frame),
    dialogTheme: DialogThemeData(shape: frame),
    popupMenuTheme: PopupMenuThemeData(shape: frame),
    // #005577 only fills and outlines; as text on #222222 it is unreadable.
    inputDecorationTheme: InputDecorationTheme(
      floatingLabelStyle: WidgetStateTextStyle.resolveWith(
        (states) => TextStyle(color: label(states)),
      ),
      border: field,
      enabledBorder: field,
      focusedBorder: OutlineInputBorder(
        borderRadius: radius,
        borderSide: const BorderSide(color: paletteAccent, width: borderWidth),
      ),
    ),
    tabBarTheme: const TabBarThemeData(
      labelColor: paletteText,
      unselectedLabelColor: paletteDim,
      indicatorColor: paletteAccent,
      dividerColor: paletteLine,
    ),
    progressIndicatorTheme: ProgressIndicatorThemeData(
      color: paletteText,
      linearTrackColor: paletteLine,
      circularTrackColor: Colors.transparent,
      borderRadius: squareCorners ? BorderRadius.zero : null,
    ),
    snackBarTheme: const SnackBarThemeData(
      // mako's notification colors.
      backgroundColor: paletteAccent,
      contentTextStyle: TextStyle(color: paletteText),
      actionTextColor: paletteText,
    ),
    navigationBarTheme: NavigationBarThemeData(
      backgroundColor: paletteBackground,
      indicatorColor: paletteAccent,
      indicatorShape: squareCorners ? square : null,
      iconTheme: WidgetStateProperty.resolveWith(
        (states) => IconThemeData(
          color: states.contains(WidgetState.selected)
              ? paletteText
              : paletteDim,
        ),
      ),
      labelTextStyle: WidgetStateProperty.resolveWith(
        (states) => TextStyle(
          fontSize: 12,
          color: states.contains(WidgetState.selected)
              ? paletteText
              : paletteDim,
        ),
      ),
    ),
    segmentedButtonTheme: SegmentedButtonThemeData(
      style: ButtonStyle(
        shape: buttonShape,
        side: WidgetStateProperty.resolveWith(
          (states) =>
              ring(states) ??
              const BorderSide(color: paletteLine, width: borderWidth),
        ),
      ),
    ),
    textSelectionTheme: const TextSelectionThemeData(
      cursorColor: paletteText,
      selectionColor: paletteAccent,
      selectionHandleColor: paletteText,
    ),
    filledButtonTheme: FilledButtonThemeData(
      style: ButtonStyle(
        shape: buttonShape,
        side: WidgetStateProperty.resolveWith(
          (states) => ring(states, filled: true) ?? BorderSide.none,
        ),
      ),
    ),
    textButtonTheme: TextButtonThemeData(
      style: ButtonStyle(
        shape: buttonShape,
        foregroundColor: WidgetStateProperty.resolveWith(
          (states) => states.contains(WidgetState.disabled)
              ? paletteText.withValues(alpha: 0.38)
              : paletteText,
        ),
        side: WidgetStateProperty.resolveWith(ring),
      ),
    ),
    iconButtonTheme: IconButtonThemeData(
      style: ButtonStyle(
        shape: buttonShape,
        side: WidgetStateProperty.resolveWith(ring),
      ),
    ),
    outlinedButtonTheme: OutlinedButtonThemeData(
      style: ButtonStyle(
        shape: buttonShape,
        foregroundColor: const WidgetStatePropertyAll(paletteText),
        side: WidgetStateProperty.resolveWith(
          (states) =>
              ring(states) ??
              const BorderSide(color: paletteLine, width: borderWidth),
        ),
      ),
    ),
    elevatedButtonTheme: ElevatedButtonThemeData(
      style: ButtonStyle(shape: buttonShape),
    ),
    floatingActionButtonTheme: FloatingActionButtonThemeData(
      shape: squareCorners ? square : null,
    ),
    bottomSheetTheme: BottomSheetThemeData(
      shape: squareCorners ? square : null,
    ),
    menuTheme: MenuThemeData(style: MenuStyle(shape: buttonShape)),
    switchTheme: SwitchThemeData(
      thumbColor: WidgetStateProperty.resolveWith(
        (states) =>
            states.contains(WidgetState.selected) ? paletteText : paletteDim,
      ),
      trackOutlineColor: WidgetStateProperty.resolveWith(
        (states) => ring(states)?.color,
      ),
      trackOutlineWidth: WidgetStateProperty.resolveWith(
        (states) => ring(states)?.width,
      ),
    ),
  );
}

/// Whether the keyboard is typing into a text field, so single-letter
/// shortcuts must stay out of the way.
bool get isTyping =>
    FocusManager.instance.primaryFocus?.context
        ?.findAncestorWidgetOfExactType<EditableText>() !=
    null;
