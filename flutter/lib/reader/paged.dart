import 'dart:async';
import 'dart:convert';
import 'dart:math' as math;
import 'dart:typed_data';
import 'dart:ui' as ui;

import 'package:flutter/gestures.dart';
import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import 'package:url_launcher/url_launcher.dart';

import '../bridge.dart';
import '../theme.dart';
import '../ui_scale.dart';
import 'common.dart';

/// One line of a PDF page's text, for selection: `x[i]` is the left edge of
/// character i; the last entry is the right edge of the last character.
typedef _Line = ({Rect r, List<int> chars, List<double> x});
typedef _PageText = ({
  List<_Line> lines,
  List<({Rect r, int? page, String uri})> links,
});

/// A place in a page's text: line and character.
typedef _Spot = ({int line, int char});

/// The reader for fixed pages: PDF and friends (page engine) and comics.
/// Pages are pictures; the page engine also has text, search and an outline.
class PagedReader extends StatefulWidget {
  /// What `book_open` answered: engine 'pages' or 'comic'.
  final Map<String, dynamic> info;
  final void Function(Map<String, Object?> position, double progress)?
  onPosition;
  const PagedReader({super.key, required this.info, this.onPosition});

  @override
  State<PagedReader> createState() => _PagedReaderState();
}

class _PagedReaderState extends State<PagedReader> {
  Map<String, dynamic> get info => widget.info;
  bool get pdf => info['engine'] == 'pages';
  int get _h => info['h'];
  String get doc => 'b${info['id']}';
  late final int count = pdf ? (info['sizes'] as List).length : info['pages'];

  /// Page sizes: points for the page engine; pixels for comics, known once seen.
  late final List<Size?> _sizes = pdf
      ? [
          for (final s in info['sizes'])
            Size((s[0] as num).toDouble(), (s[1] as num).toDouble()),
        ]
      : List.filled(count, null);
  late final List<TocEntry> _toc = [
    for (final t in info['toc'] ?? const [])
      (title: t['t'] as String, depth: t['d'] as int, target: t['p'] as int),
  ];

  int _page = 0;
  double _zoom = 1;
  late bool _rtl = info['rtl'] ?? false;
  bool _chrome = false;
  Size _view = Size.zero;
  final _vertical = ScrollController();
  final _horizontal = ScrollController();
  final _focus = FocusNode();
  final _repaint = ValueNotifier(0);
  Timer? _saving;

  /// Decoded pages by "page@width": a few around the current one.
  final _cache = <String, ui.Image>{};
  final _loading = <String>{};
  final _queue = <String, ({int page, int width, int generation})>{};
  final _latest = <int, String>{};
  int _rendering = 0;
  Timer? _renderTimer;
  double? _sliderValue;
  final _errors = <int, String>{};
  int _generation = 0;
  final _texts = <int, _PageText>{};

  List<Mark> _marks = [];
  ({int page, _Spot from, _Spot to})? _selection;
  ({int page, _Spot at})? _anchor;
  ({int page, Offset start, Rect rect})? _region;
  Offset? _down;
  bool _dragging = false;

  String _query = '';
  List<({int p, Rect r})> _hits = [];
  int _hit = -1;
  int _searchRun = 0;

  /// Two touches: the distance when they landed, and the zoom then.
  final _touches = <int, Offset>{};
  double? _pinchStart;
  double _pinchZoom = 1;

  @override
  void initState() {
    super.initState();
    prefs.addListener(_changed);
    _vertical.addListener(_scrolled);
    final p = jsonPosition(info['position']);
    _page = ((p?['p'] ?? 0) as int).clamp(0, count - 1);
    _rtl = p?['rtl'] ?? _rtl;
    loadMarks(doc).then((m) {
      if (mounted) setState(() => _marks = m);
    });
    if (_layout == 2) {
      WidgetsBinding.instance.addPostFrameCallback((_) => _jumpTo(_page));
    }
  }

  static Map<String, dynamic>? jsonPosition(Object? stored) => stored is String
      ? (const JsonDecoder().convert(stored) as Map?)?.cast<String, dynamic>()
      : null;

  @override
  void dispose() {
    prefs.removeListener(_changed);
    _saving?.cancel();
    _renderTimer?.cancel();
    _dropPending();
    _save();
    _vertical.dispose();
    _horizontal.dispose();
    _focus.dispose();
    for (final image in _cache.values) {
      image.dispose();
    }
    core(pdf ? 'pages_close' : 'comic_close', {'h': _h});
    super.dispose();
  }

  int get _layout => prefs.layout;

  void _changed() {
    // Recolored pages are different pictures.
    for (final image in _cache.values) {
      image.dispose();
    }
    _cache.clear();
    _dropPending();
    _latest.clear();
    _errors.clear();
    _generation++;
    setState(() {});
    if (_layout == 2) {
      WidgetsBinding.instance.addPostFrameCallback((_) => _jumpTo(_page));
    }
  }

  void _save() => widget.onPosition?.call({
    'p': _page,
    'rtl': _rtl,
  }, count < 2 ? 1 : _page / (count - 1));

  void _moved() {
    _saving?.cancel();
    _saving = Timer(const Duration(milliseconds: 600), _save);
  }

  // ---- pictures ----

  Size _sizeOf(int i) =>
      _sizes[i] ??
      _sizes.firstWhere((s) => s != null, orElse: () => const Size(2, 3))!;

  /// The picture of page `i` for a width in physical pixels, or null while
  /// it loads. The page engine renders at exactly that width.
  ui.Image? _image(int i, double pixels) {
    final width = pdf ? (pixels / 64).ceil() * 64 : 0;
    final key = '$i@$width@$_generation';
    _latest[i] = key;
    final have = _cache[key];
    if (have != null) {
      // Most recently used last.
      _cache.remove(key);
      _cache[key] = have;
      return have;
    }
    if (!_errors.containsKey(i) && _loading.add(key)) {
      _queue[key] = (page: i, width: width, generation: _generation);
      _renderTimer ??= Timer(const Duration(milliseconds: 16), () {
        _renderTimer = null;
        _pump();
      });
    }
    // Meanwhile, any other rendering of the page.
    return _cache.entries
        .where((e) => e.key.startsWith('$i@'))
        .firstOrNull
        ?.value;
  }

  void _dropPending() {
    for (final key in _queue.keys) {
      _loading.remove(key);
    }
    _queue.clear();
  }

  void _pump() {
    if (!mounted) return;
    final group = _group(_page);
    final wanted = {
      ..._tiles.keys,
      ...group,
      group.reduce(math.min) - 1,
      group.reduce(math.max) + 1,
    };
    _latest.removeWhere(
      (page, key) => !wanted.contains(page) && !_loading.contains(key),
    );
    for (final key in _queue.keys.toList()) {
      final job = _queue[key]!;
      if (job.generation != _generation ||
          !wanted.contains(job.page) ||
          _latest[job.page] != key) {
        _queue.remove(key);
        _loading.remove(key);
      }
    }
    while (_rendering < 2 && _queue.isNotEmpty) {
      final keys = _queue.keys.toList()
        ..sort((a, b) {
          final pa = _queue[a]!.page, pb = _queue[b]!.page;
          final visibleA = _tiles.containsKey(pa),
              visibleB = _tiles.containsKey(pb);
          if (visibleA != visibleB) return visibleA ? -1 : 1;
          return (pa - _page).abs().compareTo((pb - _page).abs());
        });
      final key = keys.first, job = _queue.remove(keys.first)!;
      _rendering++;
      _load(job.page, job.width, key, job.generation).whenComplete(() {
        _rendering--;
        _pump();
      });
    }
  }

  void _trimCache() {
    // Scroll layouts can have more than six live tiles. Evicting any of
    // those images would make the tiles reload and evict each other forever.
    while (_cache.length > math.max(6, _tiles.length + 2)) {
      final old = _cache.keys
          .where((k) => !_tiles.containsKey(int.parse(k.split('@').first)))
          .firstOrNull;
      if (old == null) break;
      _cache.remove(old)?.dispose();
    }
  }

  Future<void> _load(int i, int width, String key, int generation) async {
    try {
      final ui.Image image;
      if (pdf) {
        final Uint8List data = await core('pages_render', {
          'h': _h,
          'page': i,
          'scale': width / _sizes[i]!.width,
          if (prefs.recolor) 'paper': prefs.paper.toARGB32() & 0xffffff,
          if (prefs.recolor) 'ink': prefs.ink.toARGB32() & 0xffffff,
        });
        final header = ByteData.sublistView(data, 0, 8);
        final done = Completer<ui.Image>();
        ui.decodeImageFromPixels(
          Uint8List.sublistView(data, 8),
          header.getUint32(0, Endian.little),
          header.getUint32(4, Endian.little),
          ui.PixelFormat.rgba8888,
          done.complete,
        );
        image = await done.future;
      } else {
        image = await decodeReaderImage(
          await core('comic_page', {'h': _h, 'i': i}),
          maxPixels: 4000000,
        );
        _sizes[i] = Size(image.width.toDouble(), image.height.toDouble());
      }
      if (!mounted || generation != _generation) return image.dispose();
      _cache[key] = image;
      // Keep nearby pages; drop older renderings of the same page first.
      for (final old
          in _cache.keys
              .where((k) => k != key && k.startsWith('$i@'))
              .toList()) {
        _cache.remove(old)?.dispose();
      }
      _trimCache();
      setState(() {});
    } catch (error) {
      if (mounted && generation == _generation) {
        setState(() => _errors[i] = 'Could not load page ${i + 1}: $error');
      }
    } finally {
      _loading.remove(key);
    }
  }

  // ---- layout ----

  /// The pages shown together with page `p`: one, or a spread. The first
  /// page stands alone, like a cover.
  List<int> _group(int p) {
    if (_layout != 1 || p == 0) return [p];
    final left = p.isOdd ? p : p - 1;
    final pair = [left, if (left + 1 < count) left + 1];
    return _rtl ? pair.reversed.toList() : pair;
  }

  /// On-screen size of each page of a group, before zoom.
  List<Size> _fit(List<int> group) {
    final sizes = [for (final i in group) _sizeOf(i)];
    final height = sizes.map((s) => s.height).reduce(math.max);
    // Pages of a spread share a height.
    final widths = [for (final s in sizes) s.width * height / s.height];
    final total = widths.reduce((a, b) => a + b);
    var scale = _view.width / total;
    if (prefs.fit == 'page') scale = math.min(scale, _view.height / height);
    return [for (final w in widths) Size(w * scale, height * scale)];
  }

  /// Scroll layout: every page at the view's width (never wider than 900).
  double get _columnWidth => math.min(_view.width, 900) * _zoom * _pinchZoom;
  double _columnHeight(int i) =>
      _columnWidth * _sizeOf(i).height / _sizeOf(i).width + 8;

  double _columnTop(int page) {
    var y = 0.0;
    for (var i = 0; i < page; i++) {
      y += _columnHeight(i);
    }
    return y;
  }

  void _scrolled() {
    if (_layout != 2 || !_vertical.hasClients) return;
    var y = _vertical.offset + _view.height / 3, page = 0;
    while (page < count - 1 && y > _columnHeight(page)) {
      y -= _columnHeight(page++);
    }
    if (page != _page) {
      setState(() => _page = page);
      _moved();
    }
  }

  void _jumpTo(int page) {
    if (_layout == 2 && _vertical.hasClients) {
      _vertical.jumpTo(
        _columnTop(page).clamp(0, _vertical.position.maxScrollExtent),
      );
    } else if (_vertical.hasClients) {
      _vertical.jumpTo(0);
    }
  }

  void _goto(int page) {
    _dropPending();
    page = page.clamp(0, count - 1);
    setState(() {
      _page = page;
      _selection = null;
      _region = null;
    });
    _jumpTo(page);
    _moved();
  }

  /// Forward or back: scrolls while the page continues, then turns.
  void _turn(int step) {
    if (_vertical.hasClients) {
      final position = _vertical.position;
      final target = (position.pixels + step * position.viewportDimension * 0.9)
          .clamp(0.0, position.maxScrollExtent);
      if ((target - position.pixels).abs() > 1) {
        _vertical.animateTo(
          target,
          duration: const Duration(milliseconds: 120),
          curve: Curves.easeOut,
        );
        return;
      }
    }
    if (_layout == 2) return;
    final group = _group(_page);
    final next = step > 0
        ? group.reduce(math.max) + 1
        : group.reduce(math.min) - 1;
    if (next < 0 || next >= count) return;
    setState(() {
      _page = next;
      _selection = null;
    });
    // Going back lands at the bottom of the previous page.
    WidgetsBinding.instance.addPostFrameCallback((_) {
      if (_vertical.hasClients) {
        _vertical.jumpTo(step > 0 ? 0 : _vertical.position.maxScrollExtent);
      }
    });
    _moved();
  }

  void _setZoom(double zoom) {
    _dropPending();
    setState(() => _zoom = zoom.clamp(0.5, 6));
  }

  // ---- text (page engine) ----

  Future<_PageText> _text(int page) async {
    final have = _texts[page];
    if (have != null) return have;
    final t = await core('pages_text', {'h': _h, 'page': page});
    Rect rect(List r) => Rect.fromLTRB(
      r[0].toDouble(),
      r[1].toDouble(),
      r[2].toDouble(),
      r[3].toDouble(),
    );
    return _texts[page] = (
      lines: [
        for (final l in t['lines'])
          (
            r: rect(l['r']),
            chars: (l['t'] as String).runes.toList(),
            x: [for (final x in l['x']) (x as num).toDouble()],
          ),
      ],
      links: [
        for (final l in t['links'])
          (r: rect(l['r']), page: l['p'] as int?, uri: l['u'] as String),
      ],
    );
  }

  /// The character nearest to a point on a page (in page units).
  _Spot? _spot(_PageText text, Offset p) {
    if (text.lines.isEmpty) return null;
    var best = 0, distance = double.infinity;
    for (final (i, line) in text.lines.indexed) {
      final dy = p.dy < line.r.top
          ? line.r.top - p.dy
          : (p.dy > line.r.bottom ? p.dy - line.r.bottom : 0.0);
      final dx = p.dx < line.r.left
          ? line.r.left - p.dx
          : (p.dx > line.r.right ? p.dx - line.r.right : 0.0);
      final d = dy * 4 + dx;
      if (d < distance) {
        distance = d;
        best = i;
      }
    }
    final x = text.lines[best].x;
    var char = 0;
    while (char < x.length - 1 && (x[char] + x[char + 1]) / 2 < p.dx) {
      char++;
    }
    return (line: best, char: char);
  }

  bool _spotBefore(_Spot a, _Spot b) =>
      a.line < b.line || (a.line == b.line && a.char < b.char);

  List<Rect> _selectionRects(_PageText text, _Spot from, _Spot to) => [
    for (var l = from.line; l <= to.line; l++)
      Rect.fromLTRB(
        text.lines[l].x[l == from.line ? from.char : 0],
        text.lines[l].r.top,
        text.lines[l].x[l == to.line ? to.char : text.lines[l].x.length - 1],
        text.lines[l].r.bottom,
      ),
  ];

  String _selectionText(_PageText text, _Spot from, _Spot to) => [
    for (var l = from.line; l <= to.line; l++)
      String.fromCharCodes(
        text.lines[l].chars.sublist(
          l == from.line ? from.char : 0,
          l == to.line ? to.char : text.lines[l].chars.length,
        ),
      ),
  ].join(' ');

  /// The page under a point of the view, and the point in that page's units.
  ({int page, Offset at})? _pageAt(Offset global) {
    for (final element in _tiles.values) {
      final box = element.context.findRenderObject() as RenderBox?;
      if (box == null || !box.attached) continue;
      final local = box.globalToLocal(global);
      if (box.size.contains(local)) {
        final size = _sizeOf(element.widget.page);
        return (
          page: element.widget.page,
          at: local.scale(
            size.width / box.size.width,
            size.height / box.size.height,
          ),
        );
      }
    }
    return null;
  }

  final _tiles = <int, _PageTileState>{};

  Future<void> _dragSelect(Offset global, {required bool start}) async {
    final hit = _pageAt(global);
    if (hit == null) return;
    final region = _region;
    if (!start && region != null && region.page == hit.page) {
      _region = (
        page: hit.page,
        start: region.start,
        rect: Rect.fromPoints(region.start, hit.at),
      );
      _repaint.value++;
      return;
    }
    final spot = pdf ? _spot(await _text(hit.page), hit.at) : null;
    if (!mounted) return;
    if (spot == null) {
      if (start) {
        _selection = null;
        _anchor = null;
        _region = (
          page: hit.page,
          start: hit.at,
          rect: Rect.fromPoints(hit.at, hit.at),
        );
      }
      return;
    }
    if (start) {
      _region = null;
      _anchor = (page: hit.page, at: spot);
    } else if (_anchor != null && _anchor!.page == hit.page) {
      final a = _anchor!.at;
      _selection = _spotBefore(spot, a)
          ? (page: hit.page, from: spot, to: a)
          : (page: hit.page, from: a, to: spot);
      _repaint.value++;
    }
  }

  Future<void> _selectionAction(String action) async {
    final s = _selection;
    final region = _region;
    if (s == null && region == null) return;
    final page = s?.page ?? region!.page;
    final text = s == null ? null : await _text(page);
    if (!mounted) return;
    final rects = s == null
        ? [region!.rect]
        : _selectionRects(text!, s.from, s.to);
    final mark = await actOnSelection(
      context,
      action,
      doc,
      s == null
          ? 'Selected area on page ${page + 1}'
          : _selectionText(text!, s.from, s.to),
      {
        'p': page,
        'r': [
          for (final r in rects) [r.left, r.top, r.right, r.bottom],
        ],
        'label': 'Page ${page + 1}',
      },
    );
    if (!mounted) return;
    setState(() {
      if (mark != null) _marks.add(mark);
      _selection = null;
      _region = null;
    });
  }

  Future<void> _tap(TapUpDetails d) async {
    if (_selection != null || _region != null) {
      return setState(() {
        _selection = null;
        _region = null;
      });
    }
    final hit = _pageAt(d.globalPosition);
    if (hit != null) {
      for (final mark in _marks.where(
        (m) => m.kind == 'highlight' && m.pos['p'] == hit.page,
      )) {
        if (_markRects(mark).any((r) => r.contains(hit.at))) {
          return _markMenu(mark);
        }
      }
      if (pdf) {
        final text = await _text(hit.page);
        for (final link in text.links) {
          if (!link.r.contains(hit.at)) continue;
          if (link.page != null) return _goto(link.page!);
          if (link.uri.startsWith('http')) {
            launchUrl(
              Uri.parse(link.uri),
              mode: LaunchMode.externalApplication,
            );
          }
          return;
        }
      }
    }
    final x = d.localPosition.dx / _view.width;
    if (_layout != 2 && x < 0.3) return _turn(_rtl ? 1 : -1);
    if (_layout != 2 && x > 0.7) return _turn(_rtl ? -1 : 1);
    setState(() => _chrome = !_chrome);
  }

  List<Rect> _markRects(Mark mark) => [
    for (final r in mark.pos['r'] ?? const [])
      Rect.fromLTRB(
        (r[0] as num).toDouble(),
        (r[1] as num).toDouble(),
        (r[2] as num).toDouble(),
        (r[3] as num).toDouble(),
      ),
  ];

  Future<void> _markMenu(Mark mark) async {
    final action = await showDialog<String>(
      context: context,
      builder: (context) => SimpleDialog(
        title: Text(mark.note.isEmpty ? 'Highlight' : mark.note),
        children: [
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
    if (!mounted) return;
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
        if (!await confirmDelete(context, mark)) break;
        await deleteMark(mark);
        _marks.remove(mark);
    }
    if (mounted) setState(() => _repaint.value++);
  }

  Future<void> _bookmark() async {
    final here = _marks
        .where((m) => m.kind == 'bookmark' && m.pos['p'] == _page)
        .firstOrNull;
    if (here != null) {
      if (!await confirmDelete(context, here) || !mounted) return;
      await deleteMark(here);
      _marks.remove(here);
      if (mounted) toast(context, 'Bookmark removed');
    } else {
      _marks.add(
        await addMark(doc, 'bookmark', {
          'p': _page,
          'label': 'Page ${_page + 1}',
        }),
      );
      if (mounted) toast(context, 'Bookmarked');
    }
    if (mounted) setState(() {});
  }

  Future<void> _showMarks() async {
    final mark = await showMarks(context, _marks, () => _repaint.value++);
    if (mark != null) _goto(mark.pos['p'] ?? 0);
  }

  Future<void> _showToc() async {
    final current = _toc.lastIndexWhere((t) => (t.target as int) <= _page);
    final page = await showToc<int>(context, _toc, current);
    if (page != null) _goto(page);
  }

  Future<void> _askPage() async {
    final typed = await askText(context, 'Go to page (1–$count)', action: 'Go');
    final page = int.tryParse(typed?.trim() ?? '');
    if (page != null) _goto(page - 1);
  }

  /// Searches the whole document a few pages at a time, so the first
  /// matches show at once and pages still render meanwhile.
  Future<void> _search() async {
    final q = await askText(
      context,
      'Search in this document',
      initial: _query,
      action: 'Search',
    );
    if (q == null || !mounted) return;
    final run = ++_searchRun;
    setState(() {
      _query = q.trim();
      _hits = [];
      _hit = -1;
    });
    if (_query.isEmpty) return;
    int? from = 0;
    while (from != null && run == _searchRun && mounted) {
      final found = await core('pages_search', {
        'h': _h,
        'q': _query,
        'from': from,
        'count': 16,
      });
      if (run != _searchRun || !mounted) return;
      final first = _hits.isEmpty;
      _hits.addAll([
        for (final h in found['hits'])
          (
            p: h['p'] as int,
            r: Rect.fromLTRB(
              h['r'][0].toDouble(),
              h['r'][1].toDouble(),
              h['r'][2].toDouble(),
              h['r'][3].toDouble(),
            ),
          ),
      ]);
      from = found['next'];
      if (first && _hits.isNotEmpty) {
        // Start at the first match on or after the current page.
        final at = _hits.indexWhere((h) => h.p >= _page);
        _toHit(at < 0 ? 0 : at);
      }
      setState(() {});
    }
    if (mounted && run == _searchRun && _hits.isEmpty) {
      toast(context, 'No matches for “$_query”');
    }
  }

  void _toHit(int i) {
    if (_hits.isEmpty) return;
    _hit = i % _hits.length;
    if (_hits[_hit].p != _page || _layout == 2) _goto(_hits[_hit].p);
    setState(() {});
  }

  // ---- keys ----

  static const _help = [
    ('Space  →  PgDn  j', 'Forward'),
    ('Shift+Space  ←  PgUp  k', 'Back'),
    ('Home  End', 'First / last page'),
    ('g', 'Go to a page'),
    ('+  -  0', 'Zoom in / out / reset'),
    ('w  p', 'Fit width / whole page'),
    ('d', 'Single page, spread, scroll'),
    ('r', 'Right-to-left (manga)'),
    ('i', 'Page colors: original or theme'),
    ('t', 'Contents'),
    ('/  n  N', 'Search, next / previous match'),
    ('b  m', 'Bookmark / bookmarks and highlights'),
    ('h  c', 'Highlight / copy the selection'),
    ('s', 'Reading settings'),
    ('Tab', 'Show or hide the bars'),
    ('Esc  q', 'Close'),
  ];

  KeyEventResult _key(FocusNode node, KeyEvent event) {
    if (ModalRoute.of(context)?.isCurrent != true || isTyping || modifierHeld) {
      return KeyEventResult.ignored;
    }
    if (event is KeyUpEvent) return KeyEventResult.ignored;
    final shift = HardwareKeyboard.instance.isShiftPressed;
    final forward = _rtl ? -1 : 1;
    switch (event.logicalKey) {
      case LogicalKeyboardKey.space:
        _turn(shift ? -1 : 1);
      case LogicalKeyboardKey.pageDown ||
          LogicalKeyboardKey.keyJ ||
          LogicalKeyboardKey.arrowDown:
        _turn(1);
      case LogicalKeyboardKey.pageUp ||
          LogicalKeyboardKey.keyK ||
          LogicalKeyboardKey.arrowUp:
        _turn(-1);
      case LogicalKeyboardKey.arrowRight || LogicalKeyboardKey.keyL:
        _turn(forward);
      case LogicalKeyboardKey.arrowLeft:
        _turn(-forward);
      case LogicalKeyboardKey.home:
        _goto(0);
      case LogicalKeyboardKey.end:
        _goto(count - 1);
      case LogicalKeyboardKey.keyG:
        _askPage();
      case LogicalKeyboardKey.equal ||
          LogicalKeyboardKey.add ||
          LogicalKeyboardKey.numpadAdd:
        _setZoom(_zoom * 1.25);
      case LogicalKeyboardKey.minus || LogicalKeyboardKey.numpadSubtract:
        _setZoom(_zoom / 1.25);
      case LogicalKeyboardKey.digit0:
        _setZoom(1);
      case LogicalKeyboardKey.keyW:
        prefs.change(() => prefs.fit = 'width');
      case LogicalKeyboardKey.keyP:
        prefs.change(() => prefs.fit = 'page');
      case LogicalKeyboardKey.keyD:
        prefs.change(() => prefs.layout = (prefs.layout + 1) % 3);
      case LogicalKeyboardKey.keyR:
        setState(() => _rtl = !_rtl);
        _moved();
      case LogicalKeyboardKey.keyI when pdf:
        prefs.change(() => prefs.recolor = !prefs.recolor);
      case LogicalKeyboardKey.keyT when _toc.isNotEmpty:
        _showToc();
      case LogicalKeyboardKey.slash when pdf:
        _search();
      case LogicalKeyboardKey.keyN when _hits.isNotEmpty:
        _toHit(_hit + (shift ? _hits.length - 1 : 1));
      case LogicalKeyboardKey.keyB:
        _bookmark();
      case LogicalKeyboardKey.keyM:
        _showMarks();
      case LogicalKeyboardKey.keyH when _selection != null || _region != null:
        _selectionAction('highlight');
      case LogicalKeyboardKey.keyC when _selection != null:
        _selectionAction('copy');
      case LogicalKeyboardKey.keyS:
        showReaderSettings(context, flow: false);
      case LogicalKeyboardKey.tab:
        setState(() => _chrome = !_chrome);
      case LogicalKeyboardKey.question:
        showShortcuts(context, _help);
      case LogicalKeyboardKey.escape
          when _selection != null || _region != null || _hits.isNotEmpty:
        setState(() {
          _selection = null;
          _region = null;
          _hits = [];
          _searchRun++;
        });
      case LogicalKeyboardKey.escape || LogicalKeyboardKey.keyQ:
        Navigator.maybePop(context);
      default:
        return KeyEventResult.ignored;
    }
    return KeyEventResult.handled;
  }

  // ---- building ----

  Widget _tile(int page, Size size) =>
      _PageTile(key: ValueKey(page), reader: this, page: page, size: size);

  Widget _pages() {
    final zoom = _zoom * _pinchZoom;
    if (_layout == 2) {
      return ListView.builder(
        controller: _vertical,
        itemCount: count,
        itemBuilder: (context, i) => Center(
          child: Padding(
            padding: const EdgeInsets.only(bottom: 8),
            child: _tile(i, Size(_columnWidth, _columnHeight(i) - 8)),
          ),
        ),
      );
    }
    final group = _group(_page);
    final sizes = [for (final s in _fit(group)) s * zoom];
    return SingleChildScrollView(
      controller: _vertical,
      child: SingleChildScrollView(
        controller: _horizontal,
        scrollDirection: Axis.horizontal,
        child: ConstrainedBox(
          constraints: BoxConstraints(
            minWidth: _view.width,
            minHeight: _view.height,
          ),
          child: Center(
            child: Row(
              mainAxisSize: MainAxisSize.min,
              children: [
                for (final (i, page) in group.indexed) _tile(page, sizes[i]),
              ],
            ),
          ),
        ),
      ),
    );
  }

  @override
  Widget build(BuildContext context) {
    final group = _group(_page);
    final shown = group.length > 1
        ? '${group.reduce(math.min) + 1}–${group.reduce(math.max) + 1}'
        : '${_page + 1}';
    return Focus(
      focusNode: _focus,
      autofocus: true,
      onKeyEvent: _key,
      child: ReaderFrame(
        title: info['title'],
        chrome: _chrome,
        status: [
          _sliderValue == null
              ? 'Page $shown of $count'
              : 'Page ${_sliderValue!.round() + 1} of $count',
          if ((_zoom - 1).abs() > 0.01) '${(_zoom * 100).round()}%',
          if (_hits.isNotEmpty) 'Match ${_hit + 1} of ${_hits.length}',
        ].join('  ·  '),
        actions: [
          if (pdf) ReaderAction(Icons.search, 'Search', _search),
          if (_toc.isNotEmpty) ReaderAction(Icons.toc, 'Contents', _showToc),
          ReaderAction(Icons.bookmark_add_outlined, 'Bookmark', _bookmark),
          ReaderAction(
            Icons.bookmarks_outlined,
            'Highlights and bookmarks',
            _showMarks,
          ),
          ReaderAction(Icons.format_textdirection_r_to_l, 'Right to left', () {
            setState(() => _rtl = !_rtl);
            _moved();
          }, selected: _rtl),
          ReaderAction(
            Icons.tune,
            'Page settings',
            () => showReaderSettings(context, flow: false),
          ),
        ],
        bottom: count < 2
            ? null
            : Directionality(
                textDirection: _rtl ? TextDirection.rtl : TextDirection.ltr,
                child: Slider(
                  value: _sliderValue ?? _page.toDouble(),
                  max: count - 1,
                  onChanged: (v) => setState(() => _sliderValue = v),
                  onChangeEnd: (v) {
                    _sliderValue = null;
                    _goto(v.round());
                  },
                ),
              ),
        floating: (_selection != null || _region != null) && !_dragging
            ? SelectionBar(_selectionAction, canCopy: _selection != null)
            : null,
        body: LayoutBuilder(
          builder: (context, constraints) {
            _view = constraints.biggest;
            if (_layout != 2) {
              final group = _group(_page);
              final before = group.reduce(math.min) - 1;
              final after = group.reduce(math.max) + 1;
              final dpr = MediaQuery.devicePixelRatioOf(context);
              final atPage = _page;
              WidgetsBinding.instance.addPostFrameCallback((_) {
                if (!mounted || atPage != _page) return;
                _trimCache();
                for (final page in [before, after]) {
                  if (page >= 0 && page < count && !_tiles.containsKey(page)) {
                    final group = _group(page);
                    final pixels =
                        _fit(group)[group.indexOf(page)].width *
                        _zoom *
                        _pinchZoom *
                        dpr;
                    _image(page, pixels);
                  }
                }
              });
            }
            return Listener(
              onPointerDown: (e) {
                _focus.requestFocus();
                _down =
                    e.kind == PointerDeviceKind.mouse &&
                        e.buttons == kPrimaryButton
                    ? e.position
                    : null;
                _dragging = false;
                if (e.kind == PointerDeviceKind.touch) {
                  _touches[e.pointer] = e.position;
                  if (_touches.length == 2) {
                    final t = _touches.values.toList();
                    _pinchStart = (t[0] - t[1]).distance;
                  }
                }
              },
              onPointerMove: (e) {
                if (_touches.containsKey(e.pointer)) {
                  _touches[e.pointer] = e.position;
                  if (_touches.length == 2 &&
                      _pinchStart != null &&
                      _pinchStart! > 0) {
                    final t = _touches.values.toList();
                    setState(
                      () => _pinchZoom = (t[0] - t[1]).distance / _pinchStart!,
                    );
                  }
                }
                if (_down == null ||
                    (!_dragging && (e.position - _down!).distance < 6)) {
                  return;
                }
                if (!_dragging) {
                  _dragSelect(_down!, start: true);
                  setState(() => _dragging = true);
                }
                _dragSelect(e.position, start: false);
              },
              onPointerUp: (e) {
                if (_touches.remove(e.pointer) != null && _pinchStart != null) {
                  _pinchStart = null;
                  _setZoom(_zoom * _pinchZoom);
                  _pinchZoom = 1;
                }
                if (_dragging || _selection != null || _region != null) {
                  setState(() => _dragging = false);
                }
                _down = null;
              },
              onPointerCancel: (e) {
                _touches.remove(e.pointer);
                _pinchStart = null;
                _pinchZoom = 1;
              },
              onPointerSignal: (e) {
                if (e is! PointerScrollEvent) return;
                if (HardwareKeyboard.instance.isControlPressed) {
                  _setZoom(_zoom * (e.scrollDelta.dy < 0 ? 1.1 : 1 / 1.1));
                } else if (_layout != 2 &&
                    _vertical.hasClients &&
                    _vertical.position.maxScrollExtent <= 0) {
                  // A page that fits has nothing to scroll: the wheel turns it.
                  _turn(e.scrollDelta.dy > 0 ? 1 : -1);
                }
              },
              child: GestureDetector(
                supportedDevices: const {
                  PointerDeviceKind.touch,
                  PointerDeviceKind.stylus,
                },
                onHorizontalDragEnd: _layout == 2 || _zoom > 1.01
                    ? null
                    : (d) {
                        final v = d.primaryVelocity ?? 0;
                        if (v.abs() > 200) {
                          _turn((v < 0 ? 1 : -1) * (_rtl ? -1 : 1));
                        }
                      },
                child: GestureDetector(
                  behavior: HitTestBehavior.opaque,
                  onTapUp: _tap,
                  onLongPressStart: (d) =>
                      _dragSelect(d.globalPosition, start: true),
                  onLongPressMoveUpdate: (d) =>
                      _dragSelect(d.globalPosition, start: false),
                  child: ScrollConfiguration(
                    behavior: ScrollConfiguration.of(
                      context,
                    ).copyWith(scrollbars: false),
                    child: _pages(),
                  ),
                ),
              ),
            );
          },
        ),
      ),
    );
  }
}

/// One page: its picture, with highlights, search matches and the selection
/// drawn over it in page units.
class _PageTile extends StatefulWidget {
  final _PagedReaderState reader;
  final int page;
  final Size size;
  const _PageTile({
    super.key,
    required this.reader,
    required this.page,
    required this.size,
  });

  @override
  State<_PageTile> createState() => _PageTileState();
}

class _PageTileState extends State<_PageTile> {
  @override
  void initState() {
    super.initState();
    widget.reader._tiles[widget.page] = this;
  }

  @override
  void dispose() {
    if (widget.reader._tiles[widget.page] == this) {
      widget.reader._tiles.remove(widget.page);
    }
    super.dispose();
  }

  @override
  Widget build(BuildContext context) {
    final reader = widget.reader;
    final image = reader._image(
      widget.page,
      widget.size.width * MediaQuery.devicePixelRatioOf(context),
    );
    return SizedBox.fromSize(
      size: widget.size,
      child: CustomPaint(
        foregroundPainter: _Overlay(reader, widget.page),
        child: image == null
            ? ColoredBox(
                color: reader.pdf && !prefs.recolor
                    ? Colors.white
                    : prefs.paper,
                child: Center(
                  child: reader._errors[widget.page] != null
                      ? TextButton(
                          onPressed: () => reader.setState(
                            () => reader._errors.remove(widget.page),
                          ),
                          child: Text('${reader._errors[widget.page]}\nRetry'),
                        )
                      : const CircularProgressIndicator(),
                ),
              )
            : RawImage(
                image: image,
                fit: BoxFit.fill,
                filterQuality: FilterQuality.medium,
              ),
      ),
    );
  }
}

class _Overlay extends CustomPainter {
  final _PagedReaderState s;
  final int page;
  _Overlay(this.s, this.page) : super(repaint: s._repaint);

  @override
  void paint(Canvas canvas, Size size) {
    final unit = s._sizeOf(page);
    canvas.scale(size.width / unit.width, size.height / unit.height);
    final highlight = Paint()
      ..color = paletteAccent.withValues(alpha: 0.4)
      ..blendMode = BlendMode.multiply;
    for (final mark in s._marks.where(
      (m) => m.kind == 'highlight' && m.pos['p'] == page,
    )) {
      for (final r in s._markRects(mark)) {
        canvas.drawRect(r, highlight);
      }
    }
    for (final (i, hit) in s._hits.indexed) {
      if (hit.p == page) {
        canvas.drawRect(
          hit.r,
          Paint()
            ..color = (i == s._hit ? paletteUrgent : paletteAccent).withValues(
              alpha: 0.35,
            ),
        );
      }
    }
    final selection = s._selection;
    final region = s._region;
    if (region != null && region.page == page) {
      canvas.drawRect(
        region.rect,
        Paint()..color = paletteAccent.withValues(alpha: 0.45),
      );
    }
    final text = s._texts[page];
    if (selection != null && selection.page == page && text != null) {
      for (final r in s._selectionRects(text, selection.from, selection.to)) {
        canvas.drawRect(
          r,
          Paint()..color = paletteAccent.withValues(alpha: 0.45),
        );
      }
    }
  }

  @override
  bool shouldRepaint(_Overlay old) => true;
}
