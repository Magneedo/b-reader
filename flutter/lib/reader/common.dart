import 'dart:convert';
import 'dart:io' show Platform, Process;
import 'dart:math' as math;
import 'dart:ui' as ui;

import 'package:flutter/material.dart';
import 'package:flutter/services.dart';

import 'package:url_launcher/url_launcher.dart';

import '../bridge.dart';
import '../theme.dart';

/// Bound decoded picture memory, including compressed images with enormous dimensions.
Future<ui.Image> decodeReaderImage(
  Uint8List bytes, {
  int maxPixels = 1000000,
}) async {
  final buffer = await ui.ImmutableBuffer.fromUint8List(bytes);
  ui.ImageDescriptor? descriptor;
  ui.Codec? codec;
  try {
    descriptor = await ui.ImageDescriptor.encoded(buffer);
    final scale = math.min(
      1.0,
      math.sqrt(maxPixels / (descriptor.width * descriptor.height)),
    );
    codec = await descriptor.instantiateCodec(
      targetWidth: math.max(1, (descriptor.width * scale).floor()),
      targetHeight: math.max(1, (descriptor.height * scale).floor()),
    );
    return (await codec.getNextFrame()).image;
  } finally {
    codec?.dispose();
    descriptor?.dispose();
    buffer.dispose();
  }
}

/// Reading settings shared by every engine; saved as one JSON setting.
class ReaderPrefs extends ChangeNotifier {
  String theme = 'dark';
  String font = 'Serif';
  double size = 18;
  double lineHeight = 1.5;
  double margin = 24;
  bool justify = true;

  /// Books turn pages; off means one scrolling column per chapter.
  bool paged = true;

  /// Page engine and comics: 'page' shows the whole page, 'width' fills the width.
  String fit = 'page';

  /// 0 single page, 1 two-page spread, 2 continuous vertical scroll.
  int layout = 0;

  /// Draw PDF pages in the reading theme's colors instead of their own.
  bool recolor = false;

  /// The color new highlights get: a key of [highlightColors].
  String highlight = 'blue';

  static const themes = {
    'dark': (paper: paletteBackground, ink: paletteText, dim: paletteDim),
    // For OLED screens at night: true black, softer text.
    'black': (
      paper: Color(0xff000000),
      ink: paletteDim,
      dim: Color(0xff888888),
    ),
    'light': (
      paper: paletteText,
      ink: paletteBackground,
      dim: Color(0xff555555),
    ),
    'sepia': (
      paper: Color(0xfff4ecd8),
      ink: Color(0xff5b4636),
      dim: Color(0xff8a7560),
    ),
  };

  Color get paper => themes[theme]!.paper;
  Color get ink => themes[theme]!.ink;
  Color get dim => themes[theme]!.dim;

  /// Lines drawn on the paper: rules, quote bars, the progress track.
  Color get line => Color.lerp(paper, ink, 0.25)!;

  static const fonts = ['Serif', 'Sans', 'Mono'];

  String family([String? name]) => switch (name ?? font) {
    'Serif' => Platform.isIOS ? 'Georgia' : 'serif',
    'Sans' => Platform.isIOS ? 'Helvetica Neue' : 'sans-serif',
    'Mono' => Platform.isIOS ? 'Menlo' : 'monospace',
    final other => other,
  };

  Future<void> load() async {
    final stored = await getSetting('reader');
    if (stored == null) return;
    final m = jsonDecode(stored) as Map<String, dynamic>;
    theme = themes.containsKey(m['theme']) ? m['theme'] : theme;
    font = m['font'] ?? font;
    size = (m['size'] ?? size).toDouble();
    lineHeight = (m['lineHeight'] ?? lineHeight).toDouble();
    margin = (m['margin'] ?? margin).toDouble();
    justify = m['justify'] ?? justify;
    paged = m['paged'] ?? paged;
    fit = m['fit'] ?? fit;
    layout = m['layout'] ?? layout;
    recolor = m['recolor'] ?? recolor;
    highlight = highlightColors.containsKey(m['highlight'])
        ? m['highlight']
        : highlight;
  }

  void change(void Function() edit) {
    edit();
    notifyListeners();
    save();
  }

  /// Keeps the settings without redrawing (nothing on the page changed).
  void save() {
    setSetting(
      'reader',
      jsonEncode({
        'theme': theme,
        'font': font,
        'size': size,
        'lineHeight': lineHeight,
        'margin': margin,
        'justify': justify,
        'paged': paged,
        'fit': fit,
        'layout': layout,
        'recolor': recolor,
        'highlight': highlight,
      }),
    );
  }
}

final prefs = ReaderPrefs();

/// Fonts to offer besides Serif, Sans and Mono: iOS's book fonts, or the
/// families installed on Linux that cover English.
Future<List<String>> systemFonts() async {
  if (Platform.isIOS) {
    return const [
      'Charter',
      'Georgia',
      'Iowan Old Style',
      'Palatino',
      'Baskerville',
      'Avenir Next',
      'Helvetica Neue',
      'Menlo',
    ];
  }
  try {
    final listed = await Process.run('fc-list', [':lang=en', 'family']);
    return {
      for (final line in '${listed.stdout}'.split('\n'))
        if (line.trim().isNotEmpty)
          line.split(',').first.replaceAll('\\', '').trim(),
    }.toList()..sort();
  } catch (_) {
    return const [];
  }
}

/// Highlight colors by name; marks made before colors existed are 'blue'.
const highlightColors = {
  'blue': paletteAccent,
  'yellow': Color(0xffe8b100),
  'green': Color(0xff2e9e44),
  'pink': Color(0xffd9367a),
};

/// One table-of-contents line: where it leads is the engine's business.
typedef TocEntry = ({String title, int depth, Object target});

/// A highlight, note or bookmark as stored by the core.
class Mark {
  final int id;
  final String kind;
  final Map<String, dynamic> pos;
  final String text;
  String note;
  Mark(Map<String, dynamic> m)
    : id = m['id'],
      kind = m['kind'],
      pos = (m['pos'] as Map?)?.cast<String, dynamic>() ?? {},
      text = m['text'],
      note = m['note'];
  String get label => pos['label'] as String? ?? '';
  Color get color => highlightColors[pos['color']] ?? paletteAccent;
}

Future<List<Mark>> loadMarks(String doc) async => [
  for (final m in await core('marks', {'doc': doc}) as List) Mark(m),
];

/// Rewrites the Markdown notes when an export folder is set (Linux).
Future<void> exportMarks() async {
  final dir = await getSetting('export_dir');
  if (dir != null && dir.isNotEmpty) {
    await core('marks_export', {'dir': dir}).catchError((_) => null);
  }
}

Future<Mark> addMark(
  String doc,
  String kind,
  Map<String, Object?> pos, {
  String text = '',
  String note = '',
}) async {
  final args = {
    'doc': doc,
    'kind': kind,
    'pos': pos,
    'text': text,
    'note': note,
  };
  final made = await core('mark_add', args);
  exportMarks();
  return Mark({...args, 'id': made['id']});
}

Future<void> deleteMark(Mark mark) async {
  await core('mark_delete', {'id': mark.id});
  exportMarks();
}

/// A mark with a note asks before it goes: the note goes with it.
Future<bool> confirmDelete(BuildContext context, Mark mark) async {
  if (mark.note.trim().isEmpty) return true;
  final sure = await showDialog<bool>(
    context: context,
    builder: (context) => AlertDialog(
      content: Text(
        mark.kind == 'bookmark'
            ? 'Delete this bookmark and its note?'
            : 'Delete this highlight and its note?',
      ),
      actions: [
        TextButton(
          onPressed: () => Navigator.pop(context, false),
          child: const Text('Cancel'),
        ),
        FilledButton(
          autofocus: true,
          onPressed: () => Navigator.pop(context, true),
          child: const Text('Delete'),
        ),
      ],
    ),
  );
  return sure == true;
}

Future<void> setNote(Mark mark, String note) async {
  mark.note = note;
  await core('mark_note', {'id': mark.id, 'note': note});
  exportMarks();
}

void toast(BuildContext context, Object message) {
  ScaffoldMessenger.maybeOf(context)
    ?..hideCurrentSnackBar()
    ..showSnackBar(SnackBar(content: Text('$message')));
}

/// Asks for one line (or a note) of text; null when cancelled.
Future<String?> askText(
  BuildContext context,
  String title, {
  String initial = '',
  bool multiline = false,
  String action = 'Save',
}) {
  final field = TextEditingController(text: initial);
  return showDialog<String>(
    context: context,
    builder: (context) => AlertDialog(
      title: Text(title),
      content: SizedBox(
        width: 420,
        child: TextField(
          controller: field,
          autofocus: true,
          maxLines: multiline ? 5 : 1,
          minLines: multiline ? 3 : 1,
          onSubmitted: multiline ? null : (v) => Navigator.pop(context, v),
        ),
      ),
      actions: [
        TextButton(
          onPressed: () => Navigator.pop(context),
          child: const Text('Cancel'),
        ),
        FilledButton(
          onPressed: () => Navigator.pop(context, field.text),
          child: Text(action),
        ),
      ],
    ),
  );
}

/// A sheet listing things to jump to; pops with the chosen item. It opens
/// scrolled near row `initial` (rows are about 56 pixels high).
Future<T?> showList<T>(
  BuildContext context, {
  required String title,
  required int count,
  required Widget Function(BuildContext, int) row,
  int initial = 0,
  String empty = 'Nothing here yet.',
}) {
  var placed = initial <= 2;
  return showModalBottomSheet<T>(
    context: context,
    isScrollControlled: true,
    showDragHandle: true,
    constraints: const BoxConstraints(maxWidth: 640),
    builder: (context) => DraggableScrollableSheet(
      expand: false,
      initialChildSize: 0.7,
      maxChildSize: 0.95,
      builder: (context, scroll) {
        if (!placed) {
          placed = true;
          WidgetsBinding.instance.addPostFrameCallback((_) {
            if (!scroll.hasClients) return;
            scroll.jumpTo(
              ((initial - 2) * 56.0).clamp(0, scroll.position.maxScrollExtent),
            );
          });
        }
        return Column(
          children: [
            Padding(
              padding: const EdgeInsets.fromLTRB(16, 0, 16, 8),
              child: Text(
                title,
                style: Theme.of(context).textTheme.titleMedium,
              ),
            ),
            Expanded(
              child: count == 0
                  ? Center(child: Text(empty))
                  : ListView.builder(
                      controller: scroll,
                      itemCount: count,
                      itemBuilder: row,
                    ),
            ),
          ],
        );
      },
    ),
  );
}

Future<T?> showToc<T>(BuildContext context, List<TocEntry> toc, int current) =>
    showList<T>(
      context,
      title: 'Contents',
      count: toc.length,
      initial: current,
      empty: 'This book has no table of contents.',
      row: (context, i) => ListTile(
        autofocus: i == current,
        selected: i == current,
        selectedTileColor: paletteAccent,
        selectedColor: paletteText,
        contentPadding: EdgeInsets.only(
          left: 16.0 + 16 * toc[i].depth,
          right: 16,
        ),
        title: Text(toc[i].title, maxLines: 2, overflow: TextOverflow.ellipsis),
        onTap: () => Navigator.pop(context, toc[i].target as T),
      ),
    );

/// Bookmarks and highlights of one document. Pops with the mark to jump to.
Future<Mark?> showMarks(
  BuildContext context,
  List<Mark> marks,
  VoidCallback changed,
) => showModalBottomSheet<Mark>(
  context: context,
  isScrollControlled: true,
  showDragHandle: true,
  constraints: const BoxConstraints(maxWidth: 640),
  builder: (context) => StatefulBuilder(
    builder: (context, setState) => DraggableScrollableSheet(
      expand: false,
      initialChildSize: 0.7,
      maxChildSize: 0.95,
      builder: (context, scroll) => marks.isEmpty
          ? const Center(child: Text('No bookmarks or highlights yet.'))
          : ListView.builder(
              controller: scroll,
              itemCount: marks.length,
              itemBuilder: (context, i) {
                final mark = marks[i];
                return ListTile(
                  leading: Icon(
                    mark.kind == 'bookmark'
                        ? Icons.bookmark
                        : Icons.format_quote,
                  ),
                  title: Text(
                    mark.kind == 'bookmark' ? mark.label : mark.text,
                    maxLines: 3,
                    overflow: TextOverflow.ellipsis,
                  ),
                  subtitle: mark.kind == 'bookmark' && mark.note.isEmpty
                      ? null
                      : Text(
                          [
                            if (mark.kind != 'bookmark') mark.label,
                            mark.note,
                          ].where((s) => s.isNotEmpty).join(' · '),
                        ),
                  onTap: () => Navigator.pop(context, mark),
                  trailing: Row(
                    mainAxisSize: MainAxisSize.min,
                    children: [
                      IconButton(
                        tooltip: 'Note',
                        icon: const Icon(Icons.edit_note),
                        onPressed: () async {
                          final note = await askText(
                            context,
                            'Note',
                            initial: mark.note,
                            multiline: true,
                          );
                          if (note == null) return;
                          await setNote(mark, note);
                          setState(() {});
                        },
                      ),
                      IconButton(
                        tooltip: 'Delete',
                        icon: const Icon(Icons.delete_outline),
                        onPressed: () async {
                          if (!await confirmDelete(context, mark)) return;
                          await deleteMark(mark);
                          marks.remove(mark);
                          changed();
                          setState(() {});
                        },
                      ),
                    ],
                  ),
                );
              },
            ),
    ),
  ),
);

/// What to do with a selection: 'highlight', 'note', 'copy', 'lookup' or
/// 'clear'. An area of a picture has no text to copy or look up.
class SelectionBar extends StatelessWidget {
  final void Function(String action) onAction;
  final bool hasText;
  const SelectionBar(this.onAction, {super.key, this.hasText = true});

  @override
  Widget build(BuildContext context) {
    final actions = [
      ('highlight', Icons.border_color, 'Highlight'),
      ('note', Icons.edit_note, 'Note'),
      if (hasText) ('copy', Icons.copy, 'Copy'),
      if (hasText) ('lookup', Icons.travel_explore, 'Look up'),
      ('clear', Icons.close, 'Cancel'),
    ];
    return LayoutBuilder(
      // Labels while they fit (about 110 pixels each), icons alone on narrow
      // screens, every action still a full-size target.
      builder: (context, constraints) {
        final labels = constraints.maxWidth >= actions.length * 110 + 24;
        return Card(
          color: paletteAccent,
          child: Padding(
            padding: const EdgeInsets.symmetric(horizontal: 4),
            child: Row(
              mainAxisSize: MainAxisSize.min,
              children: [
                for (final (action, icon, label) in actions)
                  labels
                      ? TextButton.icon(
                          onPressed: () => onAction(action),
                          icon: Icon(icon, size: 18),
                          label: Text(label),
                        )
                      : IconButton(
                          tooltip: label,
                          onPressed: () => onAction(action),
                          icon: Icon(icon, size: 20),
                        ),
              ],
            ),
          ),
        );
      },
    );
  }
}

/// Acts on a selection: saves a highlight (asking for a note first if
/// wanted) or copies it. Returns the new mark, if one was made.
Future<Mark?> actOnSelection(
  BuildContext context,
  String action,
  String doc,
  String text,
  Map<String, Object?> pos,
) async {
  switch (action) {
    case 'copy':
      await Clipboard.setData(ClipboardData(text: text));
      if (context.mounted) toast(context, 'Copied');
    case 'lookup':
      await showLookup(context, text);
    case 'highlight':
      return addMark(doc, 'highlight', {
        ...pos,
        'color': prefs.highlight,
      }, text: text);
    case 'note':
      final note = await askText(context, 'Note', multiline: true);
      if (note != null) {
        return addMark(
          doc,
          'highlight',
          {...pos, 'color': prefs.highlight},
          text: text,
          note: note,
        );
      }
  }
  return null;
}

/// What a tap on a highlight offers: its color, its note, copying it, or
/// removing it. Returns true when the highlight was removed.
Future<bool> markMenu(BuildContext context, Mark mark) async {
  final action = await showDialog<String>(
    context: context,
    builder: (context) => SimpleDialog(
      title: Text(mark.note.isEmpty ? 'Highlight' : mark.note),
      children: [
        Padding(
          padding: const EdgeInsets.symmetric(horizontal: 16),
          child: Wrap(
            children: [
              for (final MapEntry(key: name, value: color)
                  in highlightColors.entries)
                IconButton(
                  tooltip: '${name[0].toUpperCase()}${name.substring(1)}',
                  onPressed: () => Navigator.pop(context, 'color:$name'),
                  icon: Icon(
                    mark.color == color ? Icons.circle : Icons.circle_outlined,
                    color: color == paletteAccent
                        ? const Color(0xff1a73e8)
                        : color,
                  ),
                ),
            ],
          ),
        ),
        SimpleDialogOption(
          onPressed: () => Navigator.pop(context, 'note'),
          child: Text(mark.note.isEmpty ? 'Add a note' : 'Edit the note'),
        ),
        SimpleDialogOption(
          onPressed: () => Navigator.pop(context, 'copy'),
          child: const Text('Copy'),
        ),
        SimpleDialogOption(
          onPressed: () => Navigator.pop(context, 'delete'),
          child: const Text('Remove highlight'),
        ),
      ],
    ),
  );
  if (!context.mounted || action == null) return false;
  if (action.startsWith('color:')) {
    final name = action.substring(6);
    mark.pos['color'] = name;
    // New highlights take the color chosen last.
    prefs
      ..highlight = name
      ..save();
    await core('mark_pos', {'id': mark.id, 'pos': mark.pos});
    return false;
  }
  switch (action) {
    case 'note':
      final note = await askText(
        context,
        'Note',
        initial: mark.note,
        multiline: true,
      );
      if (note != null) await setNote(mark, note);
    case 'copy':
      await Clipboard.setData(ClipboardData(text: mark.text));
    case 'delete':
      if (!await confirmDelete(context, mark)) return false;
      await deleteMark(mark);
      return true;
  }
  return false;
}

/// A sheet with Wiktionary's definitions and Wikipedia's summary of `text`.
Future<void> showLookup(BuildContext context, String text) {
  final found = core('lookup', {'q': text});
  return showModalBottomSheet(
    context: context,
    isScrollControlled: true,
    showDragHandle: true,
    constraints: const BoxConstraints(maxWidth: 640),
    builder: (context) => DraggableScrollableSheet(
      expand: false,
      initialChildSize: 0.6,
      maxChildSize: 0.95,
      builder: (context, scroll) => FutureBuilder(
        future: found,
        builder: (context, snapshot) {
          if (snapshot.hasError) {
            return Center(child: Text('${snapshot.error}'));
          }
          final r = snapshot.data;
          if (r == null) {
            return const Center(child: CircularProgressIndicator());
          }
          final titles = Theme.of(context).textTheme;
          const dim = TextStyle(color: paletteDim);
          final wiki = r['wiki'];
          return ListView(
            controller: scroll,
            padding: const EdgeInsets.fromLTRB(20, 0, 20, 20),
            children: [
              Text(r['word'], style: titles.titleLarge),
              for (final sense in r['senses']) ...[
                const SizedBox(height: 12),
                Text(
                  sense['part'] ?? '',
                  style: dim.copyWith(fontStyle: FontStyle.italic),
                ),
                for (final (i, d) in (sense['defs'] as List).indexed)
                  Padding(
                    padding: const EdgeInsets.only(top: 4),
                    child: Text('${i + 1}. $d'),
                  ),
              ],
              if (wiki != null) ...[
                const SizedBox(height: 16),
                const Divider(),
                Text('Wikipedia · ${wiki['title']}', style: dim),
                const SizedBox(height: 6),
                Text(wiki['extract']),
                if (wiki['url'] != null)
                  Align(
                    alignment: Alignment.centerLeft,
                    child: TextButton(
                      onPressed: () => launchUrl(
                        Uri.parse(wiki['url']),
                        mode: LaunchMode.externalApplication,
                      ),
                      child: const Text('Read on Wikipedia'),
                    ),
                  ),
              ],
            ],
          );
        },
      ),
    ),
  );
}

/// A footnote's text, from the link that points at it. True: go there.
Future<bool> showNote(BuildContext context, String text) async =>
    await showModalBottomSheet<bool>(
      context: context,
      isScrollControlled: true,
      showDragHandle: true,
      constraints: const BoxConstraints(maxWidth: 640),
      builder: (context) => SafeArea(
        child: Padding(
          padding: const EdgeInsets.fromLTRB(20, 0, 20, 12),
          child: Column(
            mainAxisSize: MainAxisSize.min,
            crossAxisAlignment: CrossAxisAlignment.start,
            children: [
              ConstrainedBox(
                constraints: BoxConstraints(
                  maxHeight: MediaQuery.sizeOf(context).height * 0.5,
                ),
                child: SingleChildScrollView(
                  child: SelectableText(
                    text,
                    style: TextStyle(
                      fontFamily: prefs.family(),
                      fontSize: prefs.size.clamp(14, 22),
                      height: 1.4,
                    ),
                  ),
                ),
              ),
              const SizedBox(height: 8),
              Wrap(
                spacing: 8,
                children: [
                  FilledButton(
                    autofocus: true,
                    onPressed: () => Navigator.pop(context, false),
                    child: const Text('Close'),
                  ),
                  OutlinedButton(
                    onPressed: () => Navigator.pop(context, true),
                    child: const Text('Go to the note'),
                  ),
                ],
              ),
            ],
          ),
        ),
      ),
    ) ==
    true;

/// "Back to …" after a jump (a link, the contents, a search hit), until a
/// few pages have been read there.
Widget backChip(String label, VoidCallback onPressed) => FilledButton.icon(
  onPressed: onPressed,
  icon: const Icon(Icons.undo, size: 18),
  label: Text(label),
);

/// A top-bar button. Its label is the tooltip, and the menu entry when the
/// bar is too narrow for every button.
class ReaderAction {
  final IconData icon;
  final String label;
  final VoidCallback onPressed;
  final IconData? selectedIcon;
  final bool selected;
  const ReaderAction(
    this.icon,
    this.label,
    this.onPressed, {
    this.selectedIcon,
    this.selected = false,
  });

  IconData get shown => selected ? selectedIcon ?? icon : icon;
}

/// The frame every reader shares: the content on its paper, with a top bar
/// (back, title, actions) and a bottom bar that hide together.
class ReaderFrame extends StatelessWidget {
  final String title;
  final bool chrome;
  final List<ReaderAction> actions;
  final Widget body;

  /// Shown in the bottom bar: usually a progress slider.
  final Widget? bottom;

  /// One line at the very bottom, visible even with the bars hidden.
  final String status;
  final Widget? floating;

  const ReaderFrame({
    super.key,
    required this.title,
    required this.chrome,
    required this.actions,
    required this.body,
    this.bottom,
    this.status = '',
    this.floating,
  });

  @override
  Widget build(BuildContext context) {
    final bar = Theme.of(context).colorScheme.surface;
    // The phone's status bar sits on the paper: dark icons on light paper.
    return AnnotatedRegion(
      value: prefs.paper.computeLuminance() > 0.4
          ? SystemUiOverlayStyle.dark
          : SystemUiOverlayStyle.light,
      child: Scaffold(
        backgroundColor: prefs.paper,
        body: SafeArea(
          child: Stack(
            children: [
              Positioned.fill(bottom: 22, child: body),
              Positioned(
                left: 0,
                right: 0,
                bottom: 0,
                height: 22,
                child: Center(
                  child: Text(
                    status,
                    maxLines: 1,
                    overflow: TextOverflow.ellipsis,
                    style: TextStyle(fontSize: 12, color: prefs.dim),
                  ),
                ),
              ),
              if (chrome) ...[
                Positioned(
                  top: 0,
                  left: 0,
                  right: 0,
                  child: Material(
                    color: bar,
                    shape: const Border(
                      bottom: BorderSide(
                        color: paletteLine,
                        width: borderWidth,
                      ),
                    ),
                    child: LayoutBuilder(
                      builder: (context, constraints) {
                        // Back, at least 96 pixels of title, then as many
                        // buttons as fit; the rest go in a menu.
                        const button = 48.0;
                        var fit =
                            ((constraints.maxWidth - button - 96) ~/ button)
                                .clamp(0, actions.length);
                        if (fit < actions.length) fit = (fit - 1).clamp(0, fit);
                        final rest = actions.sublist(fit);
                        return Row(
                          children: [
                            const BackButton(),
                            Expanded(
                              child: Text(
                                title,
                                maxLines: 1,
                                overflow: TextOverflow.ellipsis,
                                style: Theme.of(context).textTheme.titleMedium,
                              ),
                            ),
                            for (final a in actions.take(fit))
                              IconButton(
                                tooltip: a.label,
                                onPressed: a.onPressed,
                                isSelected: a.selected,
                                icon: Icon(a.icon),
                                selectedIcon: Icon(a.selectedIcon ?? a.icon),
                              ),
                            if (rest.isNotEmpty)
                              PopupMenuButton<ReaderAction>(
                                tooltip: 'More',
                                onSelected: (a) => a.onPressed(),
                                itemBuilder: (context) => [
                                  for (final a in rest)
                                    PopupMenuItem(
                                      value: a,
                                      child: ListTile(
                                        leading: Icon(a.shown),
                                        title: Text(a.label),
                                        contentPadding: EdgeInsets.zero,
                                      ),
                                    ),
                                ],
                              ),
                          ],
                        );
                      },
                    ),
                  ),
                ),
                if (bottom != null)
                  Positioned(
                    bottom: 0,
                    left: 0,
                    right: 0,
                    child: Material(
                      color: bar,
                      shape: const Border(
                        top: BorderSide(color: paletteLine, width: borderWidth),
                      ),
                      child: bottom,
                    ),
                  ),
              ],
              if (floating != null)
                Positioned(
                  left: 0,
                  right: 0,
                  bottom: 64,
                  child: Center(child: floating),
                ),
            ],
          ),
        ),
      ),
    );
  }
}

/// The settings every reader offers; `engine` picks the extra ones.
Future<void> showReaderSettings(BuildContext context, {required bool flow}) =>
    showModalBottomSheet(
      context: context,
      showDragHandle: true,
      isScrollControlled: true,
      constraints: const BoxConstraints(maxWidth: 560),
      builder: (context) => ListenableBuilder(
        listenable: prefs,
        builder: (context, _) {
          Widget slider(
            String label,
            double value,
            double min,
            double max,
            int steps,
            void Function(double) set,
          ) => Row(
            children: [
              SizedBox(width: 110, child: Text(label)),
              Expanded(
                child: Slider(
                  value: value.clamp(min, max),
                  min: min,
                  max: max,
                  divisions: steps,
                  label: value.toStringAsFixed(value < 4 ? 1 : 0),
                  onChanged: (v) => prefs.change(() => set(v)),
                ),
              ),
            ],
          );
          Widget choice<T>(
            String label,
            Map<T, String> options,
            T value,
            void Function(T) set,
          ) => Padding(
            padding: const EdgeInsets.symmetric(vertical: 6),
            // The buttons go under the label when they don't fit beside it.
            child: SizedBox(
              width: double.infinity,
              child: Wrap(
                crossAxisAlignment: WrapCrossAlignment.center,
                runSpacing: 6,
                children: [
                  SizedBox(width: 110, child: Text(label)),
                  SegmentedButton<T>(
                    showSelectedIcon: false,
                    segments: [
                      for (final o in options.entries)
                        ButtonSegment(value: o.key, label: Text(o.value)),
                    ],
                    selected: {value},
                    onSelectionChanged: (s) => prefs.change(() => set(s.first)),
                  ),
                ],
              ),
            ),
          );
          return SingleChildScrollView(
            padding: EdgeInsets.fromLTRB(
              16,
              0,
              16,
              16 + MediaQuery.viewInsetsOf(context).bottom,
            ),
            child: Column(
              mainAxisSize: MainAxisSize.min,
              children: [
                choice(
                  'Theme',
                  const {
                    'dark': 'Dark',
                    'black': 'Black',
                    'light': 'Light',
                    'sepia': 'Sepia',
                  },
                  prefs.theme,
                  (v) => prefs.theme = v,
                ),
                if (flow) ...[
                  Padding(
                    padding: const EdgeInsets.symmetric(vertical: 6),
                    child: Row(
                      children: [
                        const SizedBox(width: 110, child: Text('Font')),
                        Flexible(
                          child: OutlinedButton(
                            onPressed: () => _pickFont(context),
                            child: Text(
                              prefs.font,
                              maxLines: 1,
                              overflow: TextOverflow.ellipsis,
                              style: TextStyle(fontFamily: prefs.family()),
                            ),
                          ),
                        ),
                      ],
                    ),
                  ),
                  slider(
                    'Text size',
                    prefs.size,
                    12,
                    36,
                    24,
                    (v) => prefs.size = v,
                  ),
                  slider(
                    'Line spacing',
                    prefs.lineHeight,
                    1.0,
                    2.2,
                    12,
                    (v) => prefs.lineHeight = v,
                  ),
                  slider(
                    'Margins',
                    prefs.margin,
                    8,
                    96,
                    22,
                    (v) => prefs.margin = v,
                  ),
                  choice(
                    'Reading',
                    const {true: 'Pages', false: 'Scroll'},
                    prefs.paged,
                    (v) => prefs.paged = v,
                  ),
                  choice(
                    'Alignment',
                    const {true: 'Justified', false: 'Left'},
                    prefs.justify,
                    (v) => prefs.justify = v,
                  ),
                ] else ...[
                  choice(
                    'Layout',
                    const {0: 'Single', 1: 'Spread', 2: 'Scroll'},
                    prefs.layout,
                    (v) => prefs.layout = v,
                  ),
                  choice(
                    'Fit',
                    const {'page': 'Page', 'width': 'Width'},
                    prefs.fit,
                    (v) => prefs.fit = v,
                  ),
                  choice(
                    'Page colors',
                    const {false: 'Original', true: 'Theme'},
                    prefs.recolor,
                    (v) => prefs.recolor = v,
                  ),
                ],
              ],
            ),
          );
        },
      ),
    );

Future<void> _pickFont(BuildContext context) async {
  final fonts = [...ReaderPrefs.fonts, ...await systemFonts()];
  if (!context.mounted) return;
  final chosen = await showList<String>(
    context,
    title: 'Font',
    count: fonts.length,
    initial: math.max(0, fonts.indexOf(prefs.font)),
    row: (context, i) => ListTile(
      autofocus: fonts[i] == prefs.font,
      selected: fonts[i] == prefs.font,
      selectedTileColor: paletteAccent,
      selectedColor: paletteText,
      title: Text(
        fonts[i],
        style: TextStyle(fontFamily: prefs.family(fonts[i]), fontSize: 18),
      ),
      onTap: () => Navigator.pop(context, fonts[i]),
    ),
  );
  if (chosen != null) prefs.change(() => prefs.font = chosen);
}

/// A dialog listing keyboard shortcuts as (keys, action) rows.
Future<void> showShortcuts(BuildContext context, List<(String, String)> keys) =>
    showDialog(
      context: context,
      builder: (context) => AlertDialog(
        title: const Text('Keyboard shortcuts'),
        content: SizedBox(
          width: 420,
          child: ListView(
            shrinkWrap: true,
            children: [
              for (final (key, action) in keys)
                Padding(
                  padding: const EdgeInsets.symmetric(vertical: 3),
                  child: Row(
                    children: [
                      SizedBox(
                        width: 150,
                        child: Text(
                          key,
                          style: const TextStyle(fontFamily: 'monospace'),
                        ),
                      ),
                      Expanded(child: Text(action)),
                    ],
                  ),
                ),
            ],
          ),
        ),
        actions: [
          TextButton(
            onPressed: () => Navigator.pop(context),
            child: const Text('Close'),
          ),
        ],
      ),
    );
