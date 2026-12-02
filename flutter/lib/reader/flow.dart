import 'dart:async';
import 'dart:math' as math;
import 'dart:ui' as ui;

import 'package:flutter/gestures.dart';
import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import 'package:url_launcher/url_launcher.dart';

import '../bridge.dart';
import '../theme.dart';
import '../ui_scale.dart';
import 'common.dart';

// Span flags, as in src/html.rs.
const _bold = 1,
    _italic = 2,
    _code = 4,
    _small = 8 | 16,
    _strike = 32,
    _underline = 64;

class Span {
  final String t;
  final int f;
  final String? a;
  Span(Map m) : t = m['t'], f = m['f'] ?? 0, a = m['a'];
}

class Block {
  final String k;
  final List<Span> s;
  final int indent;
  final bool q;
  final String? src;
  late final String text = s.map((x) => x.t).join();
  Block(Map m)
    : k = m['k'],
      s = [for (final x in m['s'] ?? const []) Span(x)],
      indent = m['in'] ?? 0,
      q = m['q'] ?? false,
      src = m['src'];
}

class Chapter {
  final List<Block> blocks;
  final Map<String, int> anchors;
  Chapter(Map m)
    : blocks = [for (final b in m['blocks']) Block(b)],
      anchors = (m['anchors'] as Map).cast<String, int>();
}

/// A place in a chapter: block and UTF-16 offset into its text.
typedef Loc = ({int b, int o});
typedef Range = ({Loc from, Loc to});
typedef Hit = ({int c, int b, int o, int n, String x});

bool _before(Loc a, Loc b) => a.b < b.b || (a.b == b.b && a.o < b.o);

/// What the reflowable reader shows: a book from the core, or one article.
abstract class FlowSource {
  /// Key for marks: `b` or `a`, then the book or article id.
  String get doc;
  String get title;

  /// Text length of each chapter, for progress.
  List<int> get lens;
  List<TocEntry> get toc;
  Future<Chapter> chapter(int i);
  Future<Uint8List> resource(String src);
  Future<List<Hit>> search(String q);
  void close() {}
}

class BookSource extends FlowSource {
  final Map<String, dynamic> info;
  BookSource(this.info);
  int get _h => info['h'];
  @override
  String get doc => 'b${info['id']}';
  @override
  String get title => info['title'];
  @override
  late final List<int> lens = (info['lens'] as List).cast<int>();
  @override
  late final List<TocEntry> toc = [
    for (final t in info['toc'])
      (
        title: t['t'] as String,
        depth: t['d'] as int,
        target: (c: t['c'] as int, b: t['b'] as int),
      ),
  ];
  @override
  Future<Chapter> chapter(int i) async =>
      Chapter(await core('flow_chapter', {'h': _h, 'i': i}));
  @override
  Future<Uint8List> resource(String src) async => src.startsWith('http')
      ? await core('image', {'url': src})
      : await core('flow_resource', {'h': _h, 'path': src});
  @override
  Future<List<Hit>> search(String q) async => [
    for (final h in await core('flow_search', {'h': _h, 'q': q}))
      (
        c: h['c'] as int,
        b: h['b'] as int,
        o: h['o'] as int,
        n: h['n'] as int,
        x: h['x'] as String,
      ),
  ];
  @override
  void close() => core('flow_close', {'h': _h});
}

class ArticleSource extends FlowSource {
  final int id;
  @override
  final String title;
  final Chapter content;
  ArticleSource(this.id, this.title, this.content);
  @override
  String get doc => 'a$id';
  @override
  late final List<int> lens = [
    math.max(1, content.blocks.fold(0, (n, b) => n + b.text.length)),
  ];
  @override
  List<TocEntry> get toc => const [];
  @override
  Future<Chapter> chapter(int i) async => content;
  @override
  Future<Uint8List> resource(String src) async =>
      await core('image', {'url': src});
  @override
  Future<List<Hit>> search(String q) async {
    final hits = <Hit>[];
    final needle = q.toLowerCase();
    for (final (b, block) in content.blocks.indexed) {
      final text = block.text.toLowerCase();
      for (
        var at = text.indexOf(needle);
        at >= 0;
        at = text.indexOf(needle, at + 1)
      ) {
        final from = math.max(0, at - 40),
            to = math.min(text.length, at + needle.length + 60);
        hits.add((
          c: 0,
          b: b,
          o: at,
          n: needle.length,
          x: block.text.substring(from, to),
        ));
      }
    }
    return hits;
  }
}

/// One block laid out at the current width.
class _Laid {
  final TextPainter? text;
  final ui.Image? image;
  final double height;

  /// Indent from the column's left edge, and space above the block.
  final double x, gap;

  /// Top and height of each text line.
  final List<double> tops = [], heights = [];
  _Laid({
    this.text,
    this.image,
    required this.height,
    this.x = 0,
    this.gap = 0,
  }) {
    var y = 0.0;
    for (final line in text?.computeLineMetrics() ?? const <ui.LineMetrics>[]) {
      tops.add(y);
      heights.add(line.height);
      y += line.height;
    }
  }
}

/// The part of a block shown at `y`: lines `first` up to `last`, the text
/// painter shifted up by `shift` so that `first` starts there.
typedef _Frag = ({
  int b,
  double y,
  double height,
  double shift,
  int first,
  int last,
});

class FlowReader extends StatefulWidget {
  final FlowSource source;

  /// Saved position: {c, b, o}.
  final Map<String, dynamic>? position;
  final void Function(Map<String, Object?> position, double progress)?
  onPosition;

  /// Extra buttons for the top bar and extra shortcuts (articles use both).
  final List<ReaderAction> actions;
  final Map<LogicalKeyboardKey, VoidCallback> keys;
  final List<(String, String)> keyHelp;

  /// Always one scrolling column, whatever the setting (articles).
  final bool scroll;

  /// Called on turning past the end (1) or the start (-1): articles go on
  /// to the next one in the list.
  final void Function(int step)? beyond;

  const FlowReader({
    super.key,
    required this.source,
    this.position,
    this.onPosition,
    this.actions = const [],
    this.keys = const {},
    this.keyHelp = const [],
    this.scroll = false,
    this.beyond,
  });

  @override
  State<FlowReader> createState() => _FlowReaderState();
}

class _FlowReaderState extends State<FlowReader> {
  FlowSource get source => widget.source;
  bool get paged => prefs.paged && !widget.scroll;

  int _c = 0, _openRun = 0;
  double _scrollFraction = 0;
  Chapter? _chapter;
  String? _error;

  /// Where reading is: the first thing on the page or at the top of the view.
  Loc _at = (b: 0, o: 0);

  /// Set while opening a chapter at its end or at a fraction of it.
  double? _openAt;

  /// Whether the opening position has been shown. Before that `_c` and `_at`
  /// are placeholders, and saving them would lose the saved place.
  bool _placed = false;

  final _images = <String, ui.Image?>{};
  List<_Laid> _laid = [];
  List<List<_Frag>> _pages = [];
  List<_Frag> _column = [];
  String _laidFor = '';
  Size _size = Size.zero;
  String _lastScrollStatus = '';
  double _left = 0, _width = 0;
  int _page = 0;
  bool _jump = false;
  double? _sliderValue;

  final _scroll = ScrollController();
  final _focus = FocusNode();
  final _repaint = ValueNotifier(0);
  bool _chrome = false;
  Timer? _saving;

  List<Mark> _marks = [];
  Range? _selection;
  Loc? _anchor;
  Offset? _down;
  bool _dragging = false;
  ({int c, Range range})? _flash;

  /// Where reading was before the last jump (a link, the contents, a search
  /// hit), and how far the reader has moved since: the Back button goes
  /// once a few pages are read.
  ({int c, Loc at, String label})? _back;
  int _sinceJump = 0;
  double _countedAt = 0;

  @override
  void initState() {
    super.initState();
    prefs.addListener(_restyle);
    _scroll.addListener(_scrolled);
    final p = widget.position;
    _open(p?['c'] ?? 0, (b: p?['b'] ?? 0, o: p?['o'] ?? 0));
    loadMarks(source.doc).then((m) {
      if (mounted) setState(() => _marks = m);
    });
  }

  @override
  void dispose() {
    prefs.removeListener(_restyle);
    _saving?.cancel();
    _save();
    _scroll.dispose();
    _focus.dispose();
    _dropLayout();
    for (final image in _images.values) {
      image?.dispose();
    }
    super.dispose();
  }

  void _restyle() => setState(() => _jump = true);

  void _dropLayout() {
    for (final l in _laid) {
      l.text?.dispose();
    }
    _laid = [];
    _laidFor = '';
  }

  Future<void> _open(int c, Loc at, {double? fraction}) async {
    c = c.clamp(0, source.lens.length - 1);
    final run = ++_openRun;
    try {
      final chapter = await source.chapter(c);
      if (!mounted || run != _openRun) return;
      for (final image in _images.values) {
        image?.dispose();
      }
      _images.clear();
      _dropLayout();
      setState(() {
        _c = c;
        _chapter = chapter;
        _at = at;
        _openAt = fraction;
        _scrollFraction = fraction ?? 0;
        _jump = true;
        _selection = null;
        _error = null;
      });
      _loadImages(
        chapter,
        {for (final b in chapter.blocks) ?b.src}.toList(),
        run,
      );
    } catch (e) {
      if (mounted && run == _openRun) setState(() => _error = '$e');
    }
  }

  Future<void> _loadImages(
    Chapter chapter,
    List<String> sources,
    int run,
  ) async {
    final pixels = (32000000 / math.max(1, sources.length)).floor().clamp(
      4096,
      1000000,
    );
    for (var i = 0; i < sources.length; i += 2) {
      if (!mounted || run != _openRun) return;
      await Future.wait(
        sources.skip(i).take(2).map((src) => _loadImage(chapter, src, pixels)),
      );
    }
  }

  Future<void> _loadImage(Chapter chapter, String src, int pixels) async {
    ui.Image? image;
    try {
      image = await decodeReaderImage(
        await source.resource(src),
        maxPixels: pixels,
      );
    } catch (_) {}
    if (!mounted || chapter != _chapter) return image?.dispose();
    setState(() {
      _images[src] = image;
      _laidFor = '';
      _jump = true;
    });
  }

  // ---- layout ----

  TextStyle get _style => TextStyle(
    fontFamily: prefs.family(),
    fontSize: prefs.size,
    height: prefs.lineHeight,
    color: prefs.ink,
  );

  InlineSpan _span(Block block) {
    final heading = const {
      'h1': 1.6,
      'h2': 1.4,
      'h3': 1.2,
      'h4': 1.05,
      'h5': 1.0,
      'h6': 1.0,
    }[block.k];
    return TextSpan(
      style: _style.copyWith(
        fontSize: prefs.size * (heading ?? 1),
        fontWeight: heading != null ? FontWeight.bold : null,
        height: heading != null ? 1.25 : null,
        color: block.q ? prefs.dim : null,
        fontStyle: block.q ? FontStyle.italic : null,
      ),
      children: [
        for (final s in block.s)
          TextSpan(
            text: s.t,
            style: TextStyle(
              fontWeight: s.f & _bold != 0 ? FontWeight.bold : null,
              fontStyle: s.f & _italic != 0 ? FontStyle.italic : null,
              fontFamily: s.f & _code != 0 ? prefs.family('Mono') : null,
              fontSize: s.f & _small != 0
                  ? prefs.size * 0.75
                  : (s.f & _code != 0 ? prefs.size * 0.9 : null),
              decoration: TextDecoration.combine([
                if (s.f & _strike != 0) TextDecoration.lineThrough,
                if (s.f & _underline != 0 || s.a != null)
                  TextDecoration.underline,
              ]),
            ),
          ),
      ],
    );
  }

  double get _pageHeight => _size.height - 2 * _top;
  double get _top => math.min(prefs.margin, 32) + 8;

  void _layout(Size size) {
    _dropLayout();
    final chapter = _chapter!;
    _size = size;
    _width = math.min(size.width - 2 * prefs.margin, 760);
    _left = (size.width - _width) / 2;
    final em = prefs.size;
    for (final block in chapter.blocks) {
      final x = math.min(block.indent * em * 1.4, _width / 3);
      final heading = block.k.startsWith('h') && block.k != 'hr';
      if (block.k == 'img') {
        final image = _images[block.src];
        if (image == null) {
          _laid.add(_Laid(height: 0));
        } else {
          final scale = [
            1.0,
            (_width - x) / image.width,
            _pageHeight / image.height,
          ].reduce(math.min);
          _laid.add(
            _Laid(
              image: image,
              height: image.height * scale,
              x: x,
              gap: em * 0.7,
            ),
          );
        }
      } else if (block.k == 'hr') {
        _laid.add(_Laid(height: em, gap: em * 0.7));
      } else {
        final text = TextPainter(
          text: _span(block),
          textDirection: TextDirection.ltr,
          textAlign: prefs.justify && block.k == 'p'
              ? TextAlign.justify
              : TextAlign.start,
        )..layout(maxWidth: _width - x);
        _laid.add(
          _Laid(
            text: text,
            height: text.height,
            x: x,
            gap: em * (heading ? 1.4 : 0.7),
          ),
        );
      }
    }
    // Scroll mode: one fragment per block, stacked.
    _column = [];
    var y = _top;
    for (final (b, laid) in _laid.indexed) {
      if (laid.height == 0) continue;
      if (_column.isNotEmpty) y += laid.gap;
      _column.add((
        b: b,
        y: y,
        height: laid.height,
        shift: 0,
        first: 0,
        last: laid.tops.length,
      ));
      y += laid.height;
    }
    // Pages: blocks split between lines wherever a page fills up.
    _pages = [[]];
    y = 0;
    final limit = _pageHeight;
    void turn() {
      _pages.add([]);
      y = 0;
    }

    for (final (b, laid) in _laid.indexed) {
      if (laid.height == 0) continue;
      if (y > 0) y += laid.gap;
      if (laid.text == null) {
        if (y > 0 && y + laid.height > limit) turn();
        _pages.last.add((
          b: b,
          y: y + _top,
          height: laid.height,
          shift: 0,
          first: 0,
          last: 0,
        ));
        y += laid.height;
        continue;
      }
      final lines = laid.tops.length;
      final heading = chapter.blocks[b].k.startsWith('h');
      var first = 0;
      while (first < lines) {
        var last = first, used = 0.0;
        while (last < lines && y + used + laid.heights[last] <= limit) {
          used += laid.heights[last++];
        }
        // Nothing fits, or a heading would end the page: start a new one.
        final lonely =
            heading &&
            first == 0 &&
            limit - y - used < 3 * em * prefs.lineHeight;
        if (y > 0 && (last == first || lonely)) {
          turn();
          continue;
        }
        if (last == first) used = laid.heights[last++];
        _pages.last.add((
          b: b,
          y: y + _top,
          height: used,
          shift: laid.tops[first],
          first: first,
          last: last,
        ));
        y += used;
        first = last;
        if (first < lines) turn();
      }
    }
    if (_pages.last.isEmpty && _pages.length > 1) _pages.removeLast();
  }

  /// The offset where a fragment's text starts.
  int _startOf(_Frag f) {
    final text = _laid[f.b].text;
    return text == null || f.first == 0
        ? 0
        : text.getPositionForOffset(Offset(0, f.shift + 1)).offset;
  }

  int _pageOf(Loc at) {
    var found = 0;
    for (final (i, page) in _pages.indexed) {
      if (page.isEmpty) continue;
      final start = (b: page.first.b, o: _startOf(page.first));
      if (_before(at, start)) break;
      found = i;
    }
    return found;
  }

  /// After a layout or a move: show `_at` again.
  void _settle() {
    _jump = false;
    final fraction = _openAt;
    _openAt = null;
    if (paged) {
      _page = fraction != null
          ? (fraction * _pages.length).floor().clamp(0, _pages.length - 1)
          : _pageOf(_at);
      if (fraction != null) _atFromPage();
      _placed = true;
    } else {
      WidgetsBinding.instance.addPostFrameCallback((_) {
        if (!_scroll.hasClients) return;
        final max = _scroll.position.maxScrollExtent;
        if (max <= 0) _scrollFraction = 1;
        final frag = _column.where((f) => f.b >= _at.b).firstOrNull;
        var y = fraction != null
            ? fraction * max
            : (frag == null ? max : frag.y - _top);
        final text = frag == null ? null : _laid[frag.b].text;
        if (fraction == null && text != null && _at.o > 0 && frag!.b == _at.b) {
          y += text
              .getOffsetForCaret(TextPosition(offset: _at.o), Rect.zero)
              .dy;
        }
        _scroll.jumpTo(y.clamp(0, max));
        _placed = true;
      });
    }
  }

  void _atFromPage() {
    final page = _pages[_page];
    if (page.isNotEmpty) _at = (b: page.first.b, o: _startOf(page.first));
  }

  void _scrolled() {
    if (paged || _column.isEmpty) return;
    final y = _scroll.offset + _top;
    final frag = _column.lastWhere(
      (f) => f.y <= y + 1,
      orElse: () => _column.first,
    );
    final text = _laid[frag.b].text;
    final o = text == null || y <= frag.y
        ? 0
        : text.getPositionForOffset(Offset(0, y - frag.y + 1)).offset;
    _at = (b: frag.b, o: o);
    _placed = true;
    if ((_scroll.offset - _countedAt).abs() > _size.height) {
      _countedAt = _scroll.offset;
      _sinceJump++;
    }
    final max = _scroll.position.maxScrollExtent;
    _scrollFraction = max <= 0 ? 1 : (_scroll.offset / max).clamp(0, 1);
    _moved();
    final status = _status;
    if (status != _lastScrollStatus) {
      setState(() => _lastScrollStatus = status);
    }
  }

  /// How far through the chapter and the whole book the reader is.
  double get _chapterFraction {
    if (paged) return _pages.isEmpty ? 0 : _page / _pages.length;
    return _scrollFraction;
  }

  double get _progress {
    final total = source.lens.fold(0, (a, b) => a + b);
    final before = source.lens.take(_c).fold(0, (a, b) => a + b);
    final shown = paged
        ? (_page + 1) / math.max(1, _pages.length)
        : _chapterFraction;
    return ((before + shown * source.lens[_c]) / math.max(1, total)).clamp(
      0,
      1,
    );
  }

  void _moved() {
    _flash = null;
    _repaint.value++;
    _saving?.cancel();
    _saving = Timer(const Duration(milliseconds: 600), _save);
  }

  void _save() {
    if (!_placed) return;
    widget.onPosition?.call({'c': _c, 'b': _at.b, 'o': _at.o}, _progress);
  }

  // ---- moving ----

  void _turn(int step) {
    if (_chapter == null) return;
    _sinceJump++;
    if (paged) {
      final next = _page + step;
      if (next >= 0 && next < _pages.length) {
        setState(() {
          _page = next;
          _atFromPage();
          _selection = null;
        });
        return _moved();
      }
    } else if (_scroll.hasClients) {
      final position = _scroll.position;
      final target = (position.pixels + step * position.viewportDimension * 0.9)
          .clamp(0.0, position.maxScrollExtent);
      if ((target - position.pixels).abs() > 1) {
        _scroll.animateTo(
          target,
          duration: const Duration(milliseconds: 120),
          curve: Curves.easeOut,
        );
        return;
      }
    }
    final c = _c + step;
    if (c < 0 || c >= source.lens.length) return widget.beyond?.call(step);
    _toChapter(c, atEnd: step < 0);
  }

  void _toChapter(int c, {bool atEnd = false}) {
    if (c < 0 || c >= source.lens.length) return;
    _open(c, (
      b: 0,
      o: 0,
    ), fraction: atEnd ? 0.999999 : null).then((_) => _moved());
  }

  /// Remembers where reading is, before going somewhere else.
  void _remember() {
    if (!_placed) return;
    _back = (
      c: _c,
      at: _at,
      label: paged && _pages.isNotEmpty ? 'Back to page ${_page + 1}' : 'Back',
    );
    _sinceJump = 0;
    _countedAt = _scroll.hasClients ? _scroll.offset : 0;
  }

  Future<void> _jumpTo(int c, Loc at) async {
    _remember();
    await _goto(c, at);
  }

  void _goBack() {
    final back = _back;
    if (back == null) return;
    setState(() => _back = null);
    _goto(back.c, back.at);
  }

  Future<void> _goto(int c, Loc at) async {
    if (c != _c || _chapter == null) {
      await _open(c, at);
    } else {
      setState(() {
        _at = at;
        _jump = true;
      });
    }
    _moved();
  }

  /// Follows a link. One whose text is a mark like "12" or "*" that leads
  /// to a short passage is a footnote: it shows in a sheet first.
  Future<void> _followLink(String target, String label) async {
    if (!target.startsWith('#')) {
      launchUrl(Uri.parse(target), mode: LaunchMode.externalApplication);
      return;
    }
    final colon = target.indexOf(':');
    final c = int.tryParse(target.substring(1, colon)) ?? _c;
    final anchor = target.substring(colon + 1);
    final chapter = c == _c ? _chapter! : await source.chapter(c);
    final b = chapter.anchors[anchor];
    final note = b == null || label.trim().length > 6
        ? null
        : _noteAt(chapter, b);
    if (!mounted) return;
    if (note != null && !await showNote(context, note)) return;
    _jumpTo(c, (b: b ?? 0, o: 0));
  }

  /// The text of a footnote starting at block `b`: up to the next element
  /// another link can point at, if that is short. Null for anything else.
  static String? _noteAt(Chapter chapter, int b) {
    final starts = chapter.anchors.values.toSet();
    final parts = <String>[];
    var length = 0;
    for (var i = b; i < chapter.blocks.length && parts.length < 6; i++) {
      final block = chapter.blocks[i];
      if (i > b && starts.contains(i)) break;
      if (block.k.startsWith('h') && block.k != 'hr') return null;
      length += block.text.length;
      if (length > 1500) return null;
      if (block.text.trim().isNotEmpty) parts.add(block.text.trim());
    }
    final text = parts.join('\n\n');
    return text.length < 2 ? null : text;
  }

  // ---- pointing at text ----

  List<_Frag> get _visible =>
      paged ? (_pages.isEmpty ? const [] : _pages[_page]) : _column;

  /// The view position in the fragments' coordinates.
  Offset _content(Offset local) => paged
      ? local
      : local.translate(0, _scroll.hasClients ? _scroll.offset : 0);

  /// The place under a point, and whether the point is on its text.
  ({Loc loc, bool exact})? _hit(Offset local) {
    final p = _content(local);
    final frags = _visible;
    if (frags.isEmpty) return null;
    final frag = frags.lastWhere((f) => f.y <= p.dy, orElse: () => frags.first);
    final laid = _laid[frag.b];
    final text = laid.text;
    if (text == null) return (loc: (b: frag.b, o: 0), exact: false);
    final inText = Offset(
      p.dx - _left - laid.x,
      (p.dy - frag.y).clamp(0, frag.height - 1) + frag.shift,
    );
    final o = text.getPositionForOffset(inText).offset;
    final length = _chapter!.blocks[frag.b].text.length;
    final boxes = text.getBoxesForSelection(
      TextSelection(
        baseOffset: math.max(0, o - 1),
        extentOffset: math.min(length, o + 1),
      ),
    );
    final exact =
        p.dy <= frag.y + frag.height &&
        boxes.any((box) => box.toRect().inflate(3).contains(inText));
    return (loc: (b: frag.b, o: o), exact: exact);
  }

  Range _ordered(Loc a, Loc b) =>
      _before(b, a) ? (from: b, to: a) : (from: a, to: b);

  Range _word(Loc at) {
    final range = _laid[at.b].text?.getWordBoundary(TextPosition(offset: at.o));
    return (
      from: (b: at.b, o: range?.start ?? 0),
      to: (b: at.b, o: range?.end ?? 0),
    );
  }

  void _select(Range? range) {
    _selection = range;
    _repaint.value++;
  }

  String _textOf(Range range) {
    final blocks = _chapter!.blocks;
    return [
      for (var b = range.from.b; b <= range.to.b; b++)
        blocks[b].text.substring(
          b == range.from.b ? math.min(range.from.o, blocks[b].text.length) : 0,
          b == range.to.b
              ? math.min(range.to.o, blocks[b].text.length)
              : blocks[b].text.length,
        ),
    ].where((t) => t.isNotEmpty).join('\n');
  }

  Range _rangeOf(Mark mark) => (
    from: (b: mark.pos['b'] ?? 0, o: mark.pos['o'] ?? 0),
    to: (b: mark.pos['eb'] ?? mark.pos['b'] ?? 0, o: mark.pos['eo'] ?? 0),
  );

  Iterable<Mark> get _highlights =>
      _marks.where((m) => m.kind == 'highlight' && m.pos['c'] == _c);

  String get _chapterTitle {
    String? title;
    for (final entry in source.toc) {
      final t = entry.target as ({int c, int b});
      if (t.c > _c || (t.c == _c && t.b > _at.b)) break;
      title = entry.title;
    }
    return title ?? (source.lens.length > 1 ? 'Part ${_c + 1}' : source.title);
  }

  void _tap(Offset local) {
    if (_selection != null) return setState(() => _select(null));
    final hit = _hit(local);
    if (hit != null && hit.exact) {
      final block = _chapter!.blocks[hit.loc.b];
      var end = 0;
      for (final span in block.s) {
        end += span.t.length;
        if (hit.loc.o < end) {
          if (span.a != null) {
            _followLink(span.a!, span.t);
            return;
          }
          break;
        }
      }
      for (final mark in _highlights) {
        final range = _rangeOf(mark);
        if (!_before(hit.loc, range.from) && _before(hit.loc, range.to)) {
          _markMenu(mark);
          return;
        }
      }
    }
    final x = local.dx / _size.width;
    if (paged && x < 0.3) return _turn(-1);
    if (paged && x > 0.7) return _turn(1);
    setState(() => _chrome = !_chrome);
  }

  Future<void> _markMenu(Mark mark) async {
    if (await markMenu(context, mark)) _marks.remove(mark);
    if (mounted) setState(() => _repaint.value++);
  }

  Future<void> _selectionAction(String action) async {
    final range = _selection;
    if (range == null) return;
    final mark =
        await actOnSelection(context, action, source.doc, _textOf(range), {
          'c': _c,
          'b': range.from.b,
          'o': range.from.o,
          'eb': range.to.b,
          'eo': range.to.o,
          'label': _chapterTitle,
        });
    if (!mounted) return;
    setState(() {
      if (mark != null) _marks.add(mark);
      _select(null);
    });
  }

  Future<void> _bookmark() async {
    final block = _chapter?.blocks.elementAtOrNull(_at.b);
    final here = _marks
        .where(
          (m) =>
              m.kind == 'bookmark' && m.pos['c'] == _c && m.pos['b'] == _at.b,
        )
        .firstOrNull;
    if (here != null) {
      if (!await confirmDelete(context, here) || !mounted) return;
      await deleteMark(here);
      _marks.remove(here);
      if (mounted) toast(context, 'Bookmark removed');
    } else {
      final text = block == null
          ? ''
          : block.text.substring(math.min(_at.o, block.text.length));
      _marks.add(
        await addMark(source.doc, 'bookmark', {
          'c': _c,
          'b': _at.b,
          'o': _at.o,
          'label': '$_chapterTitle · ${(_progress * 100).round()}%',
        }, text: text.length > 120 ? text.substring(0, 120) : text),
      );
      if (mounted) toast(context, 'Bookmarked');
    }
    if (mounted) setState(() {});
  }

  Future<void> _showMarks() async {
    final mark = await showMarks(context, _marks, () => _repaint.value++);
    if (mark != null) {
      _jumpTo(mark.pos['c'] ?? 0, (
        b: mark.pos['b'] ?? 0,
        o: mark.pos['o'] ?? 0,
      ));
    }
  }

  Future<void> _showToc() async {
    final toc = source.toc;
    var current = -1;
    for (final (i, entry) in toc.indexed) {
      final t = entry.target as ({int c, int b});
      if (t.c < _c || (t.c == _c && t.b <= _at.b)) current = i;
    }
    final target = await showToc<({int c, int b})>(context, toc, current);
    if (target != null) _jumpTo(target.c, (b: target.b, o: 0));
  }

  Future<void> _search() async {
    final q = await askText(
      context,
      'Search in this ${widget.scroll ? 'article' : 'book'}',
      action: 'Search',
    );
    if (q == null || q.trim().isEmpty || !mounted) return;
    final hits = await source.search(q.trim());
    if (!mounted) return;
    final hit = await showList<Hit>(
      context,
      title:
          '${hits.length}${hits.length >= 300 ? '+' : ''} matches for “${q.trim()}”',
      count: hits.length,
      empty: 'No matches.',
      row: (context, i) => ListTile(
        dense: true,
        title: Text(hits[i].x, maxLines: 2, overflow: TextOverflow.ellipsis),
        subtitle: source.lens.length > 1 ? Text('Part ${hits[i].c + 1}') : null,
        onTap: () => Navigator.pop(context, hits[i]),
      ),
    );
    if (hit == null) return;
    await _jumpTo(hit.c, (b: hit.b, o: hit.o));
    _flash = (
      c: hit.c,
      range: (from: (b: hit.b, o: hit.o), to: (b: hit.b, o: hit.o + hit.n)),
    );
    _repaint.value++;
  }

  // ---- keys ----

  static const _help = [
    ('Space  →  PgDn  j', 'Next page'),
    ('Shift+Space  ←  PgUp  k', 'Previous page'),
    ('[  ]', 'Previous / next chapter'),
    ('Home  End', 'Start / end of the chapter'),
    ('t', 'Contents'),
    ('/', 'Search'),
    ('b', 'Bookmark this place'),
    ('m', 'Bookmarks and highlights'),
    ('Backspace', 'Back to where you were before a jump'),
    ('h  c', 'Highlight / copy the selection'),
    ('+  -', 'Text size'),
    ('s', 'Reading settings'),
    ('v', 'Pages or scrolling'),
    ('Tab', 'Show or hide the bars'),
    ('Esc  q', 'Close'),
  ];

  KeyEventResult _key(FocusNode node, KeyEvent event) {
    if (ModalRoute.of(context)?.isCurrent != true || isTyping || modifierHeld) {
      return KeyEventResult.ignored;
    }
    if (event is KeyUpEvent) return KeyEventResult.ignored;
    final key = event.logicalKey;
    final shift = HardwareKeyboard.instance.isShiftPressed;
    final extra = widget.keys[key];
    if (extra != null) {
      extra();
      return KeyEventResult.handled;
    }
    switch (key) {
      case LogicalKeyboardKey.space:
        _turn(shift ? -1 : 1);
      case LogicalKeyboardKey.arrowRight ||
          LogicalKeyboardKey.pageDown ||
          LogicalKeyboardKey.keyJ ||
          LogicalKeyboardKey.keyL:
        _turn(1);
      case LogicalKeyboardKey.arrowLeft ||
          LogicalKeyboardKey.pageUp ||
          LogicalKeyboardKey.keyK:
        _turn(-1);
      case LogicalKeyboardKey.arrowDown when !paged:
        _scroll.jumpTo(
          (_scroll.offset + 60).clamp(0, _scroll.position.maxScrollExtent),
        );
      case LogicalKeyboardKey.arrowUp when !paged:
        _scroll.jumpTo(
          (_scroll.offset - 60).clamp(0, _scroll.position.maxScrollExtent),
        );
      case LogicalKeyboardKey.arrowDown:
        _turn(1);
      case LogicalKeyboardKey.arrowUp:
        _turn(-1);
      case LogicalKeyboardKey.bracketRight:
        _toChapter(_c + 1);
      case LogicalKeyboardKey.bracketLeft:
        _toChapter(_c - 1);
      case LogicalKeyboardKey.home:
        _goto(_c, (b: 0, o: 0));
      case LogicalKeyboardKey.end:
        _open(_c, _at, fraction: 0.999999).then((_) => _moved());
      case LogicalKeyboardKey.keyT:
        _showToc();
      case LogicalKeyboardKey.slash:
        _search();
      case LogicalKeyboardKey.keyB:
        _bookmark();
      case LogicalKeyboardKey.keyM:
        _showMarks();
      case LogicalKeyboardKey.backspace when _back != null:
        _goBack();
      case LogicalKeyboardKey.keyH when _selection != null:
        _selectionAction('highlight');
      case LogicalKeyboardKey.keyC when _selection != null:
        _selectionAction('copy');
      case LogicalKeyboardKey.equal ||
          LogicalKeyboardKey.add ||
          LogicalKeyboardKey.numpadAdd:
        prefs.change(() => prefs.size = math.min(36, prefs.size + 1));
      case LogicalKeyboardKey.minus || LogicalKeyboardKey.numpadSubtract:
        prefs.change(() => prefs.size = math.max(12, prefs.size - 1));
      case LogicalKeyboardKey.keyS:
        showReaderSettings(context, flow: true);
      case LogicalKeyboardKey.keyV when !widget.scroll:
        prefs.change(() => prefs.paged = !prefs.paged);
      case LogicalKeyboardKey.tab:
        setState(() => _chrome = !_chrome);
      case LogicalKeyboardKey.question:
        showShortcuts(context, [..._help, ...widget.keyHelp]);
      case LogicalKeyboardKey.escape when _selection != null:
        setState(() => _select(null));
      case LogicalKeyboardKey.escape || LogicalKeyboardKey.keyQ:
        Navigator.maybePop(context);
      default:
        return KeyEventResult.ignored;
    }
    return KeyEventResult.handled;
  }

  // ---- building ----

  /// Reading time for `chars` characters at about 230 words a minute.
  static String _time(num chars) {
    final minutes = (chars / 6 / 230).ceil();
    return minutes < 60
        ? '$minutes min'
        : '${minutes ~/ 60} h${minutes % 60 > 0 ? ' ${minutes % 60} min' : ''}';
  }

  String get _bookLeft {
    final total = source.lens.fold(0, (a, b) => a + b);
    return '${_time((1 - _progress) * total)} left in the book';
  }

  String get _status {
    if (_chapter == null) return '';
    final left = ((1 - _chapterFraction) * source.lens[_c] / 6 / 230).ceil();
    return [
      if (source.lens.length > 1) _chapterTitle,
      if (paged) 'Page ${_page + 1} of ${_pages.length}',
      if (left > 0)
        '$left min left${source.lens.length > 1 ? ' in chapter' : ''}',
      '${(_progress * 100).round()}%',
    ].join('  ·  ');
  }

  _FlowPainter _painter(List<_Frag> frags, double origin) =>
      _FlowPainter(this, frags, origin);

  @override
  Widget build(BuildContext context) {
    return Focus(
      focusNode: _focus,
      autofocus: true,
      onKeyEvent: _key,
      child: ReaderFrame(
        title: source.title,
        chrome: _chrome,
        status: _status,
        actions: [
          ...widget.actions,
          ReaderAction(Icons.search, 'Search', _search),
          if (source.toc.isNotEmpty)
            ReaderAction(Icons.toc, 'Contents', _showToc),
          ReaderAction(Icons.bookmark_add_outlined, 'Bookmark', _bookmark),
          ReaderAction(
            Icons.bookmarks_outlined,
            'Highlights and bookmarks',
            _showMarks,
          ),
          ReaderAction(
            Icons.text_format,
            'Reading settings',
            () => showReaderSettings(context, flow: true),
          ),
        ],
        bottom: source.lens.length < 2
            ? null
            : Row(
                children: [
                  Expanded(
                    child: Slider(
                      value: _sliderValue ?? _progress,
                      label: '${((_sliderValue ?? _progress) * 100).round()}%',
                      onChanged: (v) => setState(() => _sliderValue = v),
                      onChangeEnd: (v) {
                        setState(() => _sliderValue = null);
                        final total = source.lens.fold(0, (a, b) => a + b);
                        var before = 0, c = 0;
                        while (c < source.lens.length - 1 &&
                            before + source.lens[c] < v * total) {
                          before += source.lens[c++];
                        }
                        _remember();
                        _open(
                          c,
                          (b: 0, o: 0),
                          fraction: ((v * total - before) / source.lens[c])
                              .clamp(0, 0.999999),
                        ).then((_) => _moved());
                      },
                    ),
                  ),
                  Padding(
                    padding: const EdgeInsets.only(right: 16),
                    child: Text(
                      _bookLeft,
                      style: const TextStyle(fontSize: 12, color: paletteDim),
                    ),
                  ),
                ],
              ),
        floating: _selection != null && !_dragging
            ? SelectionBar(_selectionAction)
            : _back != null && _sinceJump < 6
            ? backChip(_back!.label, _goBack)
            : null,
        body: _error != null
            ? Center(
                child: Text(_error!, style: TextStyle(color: prefs.ink)),
              )
            : _chapter == null
            ? const SizedBox()
            : LayoutBuilder(
                builder: (context, constraints) {
                  final size = constraints.biggest;
                  // Numbers, not '$size': release builds strip dart:ui's
                  // toString, so every Size would read the same.
                  final key =
                      '${size.width} ${size.height} ${prefs.font} ${prefs.size} ${prefs.lineHeight} ${prefs.margin} ${prefs.justify} ${prefs.theme}';
                  final relaid = key != _laidFor;
                  if (relaid) {
                    _layout(size);
                    _laidFor = key;
                    _jump = true;
                  }
                  if (_jump) _settle();
                  // ReaderFrame builds its status before this pagination pass.
                  // Refresh it after opening or resizing, once pages are known.
                  if (relaid) {
                    WidgetsBinding.instance.addPostFrameCallback((_) {
                      if (mounted) setState(() {});
                    });
                  }
                  return Listener(
                    onPointerDown: (e) {
                      _focus.requestFocus();
                      _down =
                          e.kind == PointerDeviceKind.mouse &&
                              e.buttons == kPrimaryButton
                          ? e.localPosition
                          : null;
                      _dragging = false;
                    },
                    onPointerMove: (e) {
                      if (_down == null ||
                          (!_dragging &&
                              (e.localPosition - _down!).distance < 6)) {
                        return;
                      }
                      if (!_dragging) {
                        _anchor = _hit(_down!)?.loc;
                        setState(() => _dragging = true);
                      }
                      final to = _hit(e.localPosition)?.loc;
                      if (_anchor != null && to != null) {
                        _select(_ordered(_anchor!, to));
                      }
                    },
                    onPointerUp: (e) {
                      if (_dragging) setState(() => _dragging = false);
                      _down = null;
                    },
                    onPointerSignal: (e) {
                      // The wheel turns pages; in scroll mode the list handles it.
                      if (paged &&
                          e is PointerScrollEvent &&
                          e.scrollDelta.dy != 0) {
                        _turn(e.scrollDelta.dy > 0 ? 1 : -1);
                      }
                    },
                    // Swiping turns pages on touch only: a mouse drag selects text.
                    child: GestureDetector(
                      supportedDevices: const {
                        PointerDeviceKind.touch,
                        PointerDeviceKind.stylus,
                      },
                      onHorizontalDragEnd: !paged
                          ? null
                          : (d) {
                              final v = d.primaryVelocity ?? 0;
                              if (v.abs() > 200) _turn(v < 0 ? 1 : -1);
                            },
                      child: GestureDetector(
                        behavior: HitTestBehavior.opaque,
                        onTapUp: (d) => _tap(d.localPosition),
                        onLongPressStart: (d) {
                          final hit = _hit(d.localPosition);
                          if (hit == null) return;
                          final word = _word(hit.loc);
                          _anchor = word.from;
                          setState(() => _select(word));
                        },
                        onLongPressMoveUpdate: (d) {
                          final hit = _hit(d.localPosition);
                          if (hit != null && _anchor != null) {
                            _select(_ordered(_anchor!, _word(hit.loc).to));
                          }
                        },
                        child: paged
                            ? CustomPaint(
                                size: size,
                                painter: _painter(_pages[_page], 0),
                              )
                            : ListView.builder(
                                controller: _scroll,
                                padding: EdgeInsets.symmetric(vertical: _top),
                                itemCount: _column.length,
                                itemBuilder: (context, i) {
                                  final frag = _column[i];
                                  final next = i + 1 < _column.length
                                      ? _column[i + 1].y
                                      : frag.y + frag.height;
                                  return CustomPaint(
                                    size: Size(size.width, next - frag.y),
                                    painter: _painter([frag], frag.y),
                                  );
                                },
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

class _FlowPainter extends CustomPainter {
  final _FlowReaderState s;
  final List<_Frag> frags;

  /// Subtracted from every fragment's y (a scroll item draws its fragment at 0).
  final double origin;
  final List<_Laid> laid;
  _FlowPainter(this.s, this.frags, this.origin)
    : laid = s._laid,
      super(repaint: s._repaint);

  @override
  void paint(Canvas canvas, Size size) {
    if (!identical(laid, s._laid)) return;
    final blocks = s._chapter!.blocks;
    final ranges = [
      for (final mark in s._highlights)
        (s._rangeOf(mark), mark.color.withValues(alpha: 0.55)),
      if (s._selection != null) (s._selection!, paletteAccent),
      if (s._flash != null && s._flash!.c == s._c)
        (s._flash!.range, paletteUrgent.withValues(alpha: 0.5)),
    ];
    for (final f in frags) {
      final l = laid[f.b];
      final x = s._left + l.x, y = f.y - origin;
      final block = blocks[f.b];
      if (block.q) {
        canvas.drawRect(
          Rect.fromLTWH(x - prefs.size * 0.7, y, 3, f.height),
          Paint()..color = prefs.line,
        );
      }
      if (l.image != null) {
        final image = l.image!;
        final w = image.width * f.height / image.height;
        canvas.drawImageRect(
          image,
          Rect.fromLTWH(0, 0, image.width.toDouble(), image.height.toDouble()),
          Rect.fromLTWH(s._left + (s._width - w) / 2, y, w, f.height),
          Paint()..filterQuality = FilterQuality.medium,
        );
      } else if (l.text == null) {
        canvas.drawRect(
          Rect.fromLTWH(
            s._left + s._width / 4,
            y + f.height / 2,
            s._width / 2,
            1,
          ),
          Paint()..color = prefs.line,
        );
      } else {
        canvas.save();
        canvas.clipRect(Rect.fromLTWH(0, y, size.width, f.height));
        final at = Offset(x, y - f.shift);
        for (final (range, color) in ranges) {
          if (f.b < range.from.b || f.b > range.to.b) continue;
          final from = f.b == range.from.b ? range.from.o : 0;
          final to = f.b == range.to.b ? range.to.o : block.text.length;
          for (final box in l.text!.getBoxesForSelection(
            TextSelection(baseOffset: from, extentOffset: to),
          )) {
            canvas.drawRect(box.toRect().shift(at), Paint()..color = color);
          }
        }
        l.text!.paint(canvas, at);
        canvas.restore();
      }
    }
  }

  @override
  bool shouldRepaint(_FlowPainter old) => true;
}
