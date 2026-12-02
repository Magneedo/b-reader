import 'dart:io';

import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import 'package:path_provider/path_provider.dart';

import 'bridge.dart';
import 'feeds.dart';
import 'library.dart';
import 'reader/common.dart';
import 'search.dart';
import 'settings.dart';
import 'theme.dart';
import 'ui_scale.dart';

Future<void> main(List<String> args) async {
  WidgetsFlutterBinding.ensureInitialized();
  await core('init', {
    'data': (await getApplicationSupportDirectory()).path,
    'cache': (await getApplicationCacheDirectory()).path,
  });
  await prefs.load();
  await loadUiScale();
  squareCorners.value = (await getSetting('square')) == '1';
  runApp(App(open: args.firstOrNull));
}

class App extends StatelessWidget {
  /// A file named on the command line: added to the library and opened.
  final String? open;
  const App({super.key, this.open});

  @override
  Widget build(BuildContext context) => ValueListenableBuilder(
    valueListenable: squareCorners,
    builder: (context, square, _) => MaterialApp(
      title: 'B-Reader',
      debugShowCheckedModeBanner: false,
      theme: dwlTheme(showFocusOutline: true, squareCorners: square),
      // Light status bar icons on the dark pages (readers set their own).
      builder: (context, child) => AnnotatedRegion(
        value: SystemUiOverlayStyle.light,
        child: CallbackShortcuts(
          bindings: uiScaleShortcuts,
          child: UiScaled(child: child ?? const SizedBox.shrink()),
        ),
      ),
      home: Shell(open: open),
    ),
  );
}

/// The four pages and the bar that switches between them: a rail beside
/// wide windows, a bottom bar on narrow ones.
class Shell extends StatefulWidget {
  final String? open;
  const Shell({super.key, this.open});

  @override
  State<Shell> createState() => _ShellState();
}

class _ShellState extends State<Shell> {
  int _index = 0;
  final _feeds = GlobalKey<FeedsPageState>();
  final _library = GlobalKey<LibraryPageState>();
  final _search = GlobalKey<SearchPageState>();
  final _settings = GlobalKey<SettingsPageState>();
  final _focus = FocusNode(debugLabel: 'shell');

  static const _pages = [
    (Icons.rss_feed, 'Feeds'),
    (Icons.menu_book_outlined, 'Library'),
    (Icons.search, 'Search'),
    (Icons.settings_outlined, 'Settings'),
  ];

  @override
  void initState() {
    super.initState();
    FocusManager.instance.addListener(_keepFocus);
    // Files a later launch hands over (Linux, see my_application.cc) or
    // other apps open in B-Reader (iOS, see AppDelegate.swift).
    const channel = MethodChannel('breader/open');
    channel.setMethodCallHandler((call) async {
      if (call.method == 'open' && call.arguments is String) {
        await _openFile(call.arguments as String);
      }
    });
    if (Platform.isIOS) {
      // Those that arrived before this handler existed.
      channel
          .invokeListMethod<String>('pending')
          .then((paths) async {
            for (final path in paths ?? const <String>[]) {
              await _openFile(path);
            }
          })
          .catchError((_) {});
    }
    final path = widget.open;
    if (path == null) return;
    _index = 1;
    WidgetsBinding.instance.addPostFrameCallback((_) => _openFile(path));
  }

  /// Adds a file to the library and opens it.
  Future<void> _openFile(String path) async {
    if (_index != 1) setState(() => _index = 1);
    try {
      final book = await core('book_import', {
        'path': File(path).absolute.path,
      });
      if (mounted) await openBook(context, book['id']);
    } catch (e) {
      if (mounted) toast(context, e);
    }
    _library.currentState?.load();
  }

  @override
  void dispose() {
    FocusManager.instance.removeListener(_keepFocus);
    _focus.dispose();
    super.dispose();
  }

  /// Focus that falls back to the page itself (a sign-in form that closed,
  /// a click outside a text field) sits above the shortcut handler, so the
  /// keys would go nowhere. Hand it back to the shell.
  void _keepFocus() {
    bool lost() {
      if (!mounted || ModalRoute.of(context)?.isCurrent != true) return false;
      final primary = FocusManager.instance.primaryFocus;
      final scope = FocusScope.of(context);
      return primary == null ||
          primary == scope ||
          scope.ancestors.contains(primary);
    }

    if (!lost()) return;
    WidgetsBinding.instance.addPostFrameCallback((_) {
      if (lost()) _focus.requestFocus();
    });
  }

  void _go(int index) {
    setState(() => _index = index);
    if (index == 1) _library.currentState?.load();
    if (index == 3) _settings.currentState?.reloadAccount();
  }

  KeyEventResult _key(FocusNode node, KeyEvent event) {
    if (ModalRoute.of(context)?.isCurrent != true) {
      return KeyEventResult.ignored;
    }
    if (event is KeyUpEvent || modifierHeld) return KeyEventResult.ignored;
    final key = event.logicalKey;
    if (isTyping) {
      // Escape leaves a search field, back to the page's shortcuts.
      if (key != LogicalKeyboardKey.escape) return KeyEventResult.ignored;
      node.requestFocus();
      return KeyEventResult.handled;
    }
    final digit = const [
      LogicalKeyboardKey.digit1,
      LogicalKeyboardKey.digit2,
      LogicalKeyboardKey.digit3,
      LogicalKeyboardKey.digit4,
    ].indexOf(key);
    if (digit >= 0) {
      _go(digit);
    } else if (key == LogicalKeyboardKey.slash) {
      if (_index == 3) _go(2);
      WidgetsBinding.instance.addPostFrameCallback((_) {
        [
          _feeds.currentState?.focusSearch,
          _library.currentState?.focusSearch,
          _search.currentState?.focusSearch,
        ][_index]?.call();
      });
    } else if (key == LogicalKeyboardKey.question) {
      showShortcuts(context, [
        ('1  2  3  4', 'Feeds, Library, Search, Settings'),
        ('/', 'Search this page'),
        ('Esc', 'Leave the search field'),
        ('Ctrl+=  Ctrl+-  Ctrl+0', 'UI scale: larger, smaller, 100%'),
        if (_index == 0) ...FeedsPageState.keyHelp,
        if (_index == 1) ...const [
          ('Arrows, Enter', 'Choose and open a book'),
          ('x', 'Book details and actions'),
          ('r', 'Sync with the book server'),
        ],
      ]);
    } else if (_index == 1 && key == LogicalKeyboardKey.keyR) {
      _library.currentState?.sync();
    } else if (_index != 0 ||
        !(_feeds.currentState?.handleKey(event) ?? false)) {
      return KeyEventResult.ignored;
    }
    return KeyEventResult.handled;
  }

  @override
  Widget build(BuildContext context) {
    final wide = MediaQuery.sizeOf(context).width >= 720;
    final pages = IndexedStack(
      index: _index,
      children: [
        FeedsPage(key: _feeds),
        LibraryPage(key: _library),
        SearchPage(key: _search),
        SettingsPage(
          key: _settings,
          onFeedsChanged: () => _feeds.currentState?.accountChanged(),
          onLibraryChanged: () => _library.currentState?.load(),
        ),
      ],
    );
    return Focus(
      focusNode: _focus,
      autofocus: true,
      onKeyEvent: _key,
      child: Scaffold(
        body: SafeArea(
          child: wide
              ? Row(
                  children: [
                    NavigationRail(
                      selectedIndex: _index,
                      onDestinationSelected: _go,
                      labelType: NavigationRailLabelType.all,
                      destinations: [
                        for (final (icon, label) in _pages)
                          NavigationRailDestination(
                            icon: Icon(icon),
                            label: Text(label),
                          ),
                      ],
                    ),
                    const VerticalDivider(
                      width: borderWidth,
                      thickness: borderWidth,
                    ),
                    Expanded(child: pages),
                  ],
                )
              : pages,
        ),
        bottomNavigationBar: wide
            ? null
            : NavigationBar(
                selectedIndex: _index,
                onDestinationSelected: _go,
                destinations: [
                  for (final (icon, label) in _pages)
                    NavigationDestination(icon: Icon(icon), label: label),
                ],
              ),
      ),
    );
  }
}
