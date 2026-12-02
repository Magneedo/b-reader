import 'dart:async';

import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import 'package:url_launcher/url_launcher.dart';

import 'bridge.dart';
import 'reader/common.dart';
import 'reader/flow.dart';
import 'theme.dart';

/// Sends queued read/star changes; failures wait for the next sync.
void pushChanges() => core('feeds_push').catchError((_) => null);

String _ago(int seconds) {
  final d = DateTime.now().difference(
    DateTime.fromMillisecondsSinceEpoch(seconds * 1000),
  );
  if (d.inMinutes < 60) return '${d.inMinutes.clamp(0, 59)}m';
  if (d.inHours < 24) return '${d.inHours}h';
  if (d.inDays < 30) return '${d.inDays}d';
  final date = DateTime.fromMillisecondsSinceEpoch(seconds * 1000);
  return '${date.year}-${'${date.month}'.padLeft(2, '0')}-${'${date.day}'.padLeft(2, '0')}';
}

/// A picture from the web (a feed's icon, an article's lead picture) out of
/// the core's cache; an empty square while it loads or if it fails.
class WebPicture extends StatefulWidget {
  final String url;
  final double size;
  const WebPicture(this.url, {super.key, required this.size});

  @override
  State<WebPicture> createState() => _WebPictureState();
}

class _WebPictureState extends State<WebPicture> {
  Uint8List? _bytes;

  @override
  void initState() {
    super.initState();
    _load();
  }

  @override
  void didUpdateWidget(WebPicture old) {
    super.didUpdateWidget(old);
    if (old.url != widget.url) {
      _bytes = null;
      _load();
    }
  }

  /// Fast scrolling can fill the core's picture queue; a refused picture is
  /// asked for again a few times while it is still shown.
  Future<void> _load([int attempt = 0]) async {
    final url = widget.url;
    if (url.isEmpty) return;
    try {
      final bytes = await core('image', {'url': url}) as Uint8List;
      if (mounted && url == widget.url) setState(() => _bytes = bytes);
    } catch (e) {
      if (attempt < 3 && '$e'.contains('busy')) {
        await Future.delayed(const Duration(seconds: 2));
        if (mounted && url == widget.url) _load(attempt + 1);
      }
    }
  }

  @override
  Widget build(BuildContext context) {
    final size = widget.size, bytes = _bytes;
    final empty = SizedBox.square(dimension: size);
    if (bytes == null) return empty;
    return ClipRRect(
      borderRadius: cornerRadius(context, size < 24 ? 3 : 8),
      child: Image.memory(
        bytes,
        width: size,
        height: size,
        fit: BoxFit.cover,
        gaplessPlayback: true,
        // Twice the box: a landscape picture still covers it sharply.
        cacheWidth: (2 * size * MediaQuery.devicePixelRatioOf(context)).ceil(),
        errorBuilder: (_, _, _) => empty,
      ),
    );
  }
}

class FeedsPage extends StatefulWidget {
  const FeedsPage({super.key});

  @override
  State<FeedsPage> createState() => FeedsPageState();
}

class FeedsPageState extends State<FeedsPage> {
  static const _rowHeight = 92.0;

  bool? _signedIn;
  List<Map<String, dynamic>> _feeds = [];
  int _unread = 0, _starred = 0, _pending = 0;

  /// What the list shows: a feed id, a category, or everything.
  String? _feed, _category;
  String _show = 'unread';
  List<Map<String, dynamic>> _articles = [];
  bool _more = true, _loading = false;
  int _selected = 0, _articlesRun = 0;
  (String?, String?, String, String)? _articlesScope;

  bool _syncing = false;
  String? _syncError;
  Timer? _timer;
  final _query = TextEditingController();
  final _searchFocus = FocusNode();
  final _scroll = ScrollController();

  @override
  void initState() {
    super.initState();
    _start();
    _scroll.addListener(() {
      if (_scroll.position.extentAfter < 600) _loadArticles(more: true);
    });
    _timer = Timer.periodic(const Duration(minutes: 15), (_) => sync());
  }

  @override
  void dispose() {
    _timer?.cancel();
    super.dispose();
  }

  Future<void> _start() async {
    final signedIn = (await getSetting('feeds_auth')) != null;
    if (!mounted) return;
    setState(() => _signedIn = signedIn);
    if (signedIn) {
      await reload();
      sync();
    }
  }

  /// Called when the account changes in Settings.
  void accountChanged() => _start();

  Future<void> reload() async {
    final list = await core('feeds_list');
    if (!mounted) return;
    setState(() {
      _feeds = (list['feeds'] as List).cast();
      _unread = list['unread'];
      _starred = list['starred'];
      _pending = list['pending'];
    });
    await _loadArticles();
  }

  Future<void> _loadArticles({bool more = false}) async {
    if (more && (_loading || !_more)) return;
    final run = ++_articlesRun;
    final scope = (_feed, _category, _show, _query.text);
    final last = more ? _articles.lastOrNull : null;
    _loading = true;
    if (!more && scope != _articlesScope && mounted) {
      setState(() {
        _articles = [];
        _selected = 0;
        _articlesScope = scope;
      });
    }
    try {
      final rows =
          (await core('articles', {
                    'feed': ?scope.$1,
                    'category': ?scope.$2,
                    'show': scope.$3,
                    'q': scope.$4,
                    if (last != null) 'before_published': last['published'],
                    if (last != null) 'before_id': last['id'],
                    'limit': 100,
                  })
                  as List)
              .cast<Map<String, dynamic>>();
      if (!mounted || run != _articlesRun) return;
      setState(() {
        _articles = more ? [..._articles, ...rows] : rows;
        _more = rows.length == 100;
        _selected = _selected.clamp(
          0,
          _articles.isEmpty ? 0 : _articles.length - 1,
        );
      });
    } catch (error) {
      if (mounted && run == _articlesRun) toast(context, error);
    } finally {
      if (run == _articlesRun) _loading = false;
    }
  }

  Future<void> sync() async {
    if (_syncing || _signedIn != true) return;
    setState(() => _syncing = true);
    try {
      await core('feeds_sync');
      _syncError = null;
    } catch (e) {
      _syncError = '$e';
    }
    if (!mounted) return;
    setState(() => _syncing = false);
    await reload();
  }

  void _scope({String? feed, String? category, String? show}) {
    setState(() {
      _feed = feed;
      _category = category;
      _show = show ?? (_show == 'starred' ? 'unread' : _show);
      _selected = 0;
    });
    if (_scroll.hasClients) _scroll.jumpTo(0);
    _loadArticles();
  }

  Future<void> _mark(
    Map<String, dynamic> article, {
    bool? read,
    bool? starred,
  }) async {
    setState(() {
      if (read != null) article['read'] = read;
      if (starred != null) article['starred'] = starred;
    });
    await core('article_mark', {
      'ids': [article['id']],
      'read': ?read,
      'starred': ?starred,
    });
    pushChanges();
    _counts();
  }

  Future<void> _counts() async {
    final list = await core('feeds_list');
    if (!mounted) return;
    setState(() {
      _feeds = (list['feeds'] as List).cast();
      _unread = list['unread'];
      _starred = list['starred'];
      _pending = list['pending'];
    });
  }

  Future<void> _readAll() async {
    final what = _feed != null
        ? 'this feed'
        : (_category != null ? '“$_category”' : 'every feed');
    final sure = await showDialog<bool>(
      context: context,
      builder: (context) => AlertDialog(
        content: Text('Mark all articles in $what as read?'),
        actions: [
          TextButton(
            onPressed: () => Navigator.pop(context, false),
            child: const Text('Cancel'),
          ),
          FilledButton(
            autofocus: true,
            onPressed: () => Navigator.pop(context, true),
            child: const Text('Mark read'),
          ),
        ],
      ),
    );
    if (sure != true) return;
    await core('articles_read_all', {'feed': ?_feed, 'category': ?_category});
    pushChanges();
    reload();
  }

  Future<void> _open(int index) async {
    if (index < 0 || index >= _articles.length) return;
    setState(() => _selected = index);
    await Navigator.push(
      context,
      MaterialPageRoute(
        builder: (_) => ArticleReader(articles: _articles, index: index),
      ),
    );
    if (mounted) _counts();
  }

  void _select(int index) {
    if (_articles.isEmpty) return;
    setState(() => _selected = index.clamp(0, _articles.length - 1));
    if (!_scroll.hasClients) return;
    final top = _selected * _rowHeight,
        view = _scroll.position.viewportDimension;
    if (top < _scroll.offset) _scroll.jumpTo(top);
    if (top + _rowHeight > _scroll.offset + view) {
      _scroll.jumpTo(top + _rowHeight - view);
    }
  }

  void focusSearch() => _searchFocus.requestFocus();

  static const keyHelp = [
    ('j  k  ↓  ↑', 'Next / previous article'),
    ('Enter  o', 'Open'),
    ('m', 'Read / unread'),
    ('s', 'Star'),
    ('v', 'Open in the browser'),
    ('r', 'Sync'),
    ('Shift+A', 'Mark all read'),
    ('u  a  f', 'Show unread / all / starred'),
    ('e', 'This feed: full text, rename, move, unsubscribe'),
  ];

  /// Page shortcuts, from the shell. Returns whether the key was used.
  bool handleKey(KeyEvent event) {
    final article = _articles.elementAtOrNull(_selected);
    switch (event.logicalKey) {
      case LogicalKeyboardKey.keyJ || LogicalKeyboardKey.arrowDown:
        _select(_selected + 1);
      case LogicalKeyboardKey.keyK || LogicalKeyboardKey.arrowUp:
        _select(_selected - 1);
      case LogicalKeyboardKey.enter || LogicalKeyboardKey.keyO:
        _open(_selected);
      case LogicalKeyboardKey.keyM when article != null:
        _mark(article, read: !(article['read'] as bool));
      case LogicalKeyboardKey.keyS when article != null:
        _mark(article, starred: !(article['starred'] as bool));
      case LogicalKeyboardKey.keyV when article != null:
        core('article', {'id': article['id']}).then(
          (a) => launchUrl(
            Uri.parse(a['url']),
            mode: LaunchMode.externalApplication,
          ),
        );
      case LogicalKeyboardKey.keyR:
        sync();
      case LogicalKeyboardKey.keyA
          when HardwareKeyboard.instance.isShiftPressed:
        _readAll();
      case LogicalKeyboardKey.keyU:
        _scope(feed: _feed, category: _category, show: 'unread');
      case LogicalKeyboardKey.keyA:
        _scope(feed: _feed, category: _category, show: 'all');
      case LogicalKeyboardKey.keyF:
        _scope(show: 'starred');
      case LogicalKeyboardKey.keyE:
        final feed = _feeds
            .where((f) => f['id'] == (_feed ?? article?['feed']))
            .firstOrNull;
        if (feed != null) _feedMenu(feed);
      default:
        return false;
    }
    return true;
  }

  Widget _sidebar(BuildContext context) {
    void closeDrawer() {
      if (Scaffold.maybeOf(context)?.isDrawerOpen ?? false) {
        Navigator.pop(context);
      }
    }

    Widget row(
      Widget icon,
      String title,
      int count,
      bool selected,
      VoidCallback onTap, {
      double indent = 0,
      VoidCallback? onMenu,
    }) => GestureDetector(
      onSecondaryTap: onMenu,
      child: ListTile(
        dense: true,
        selected: selected,
        selectedTileColor: paletteAccent,
        selectedColor: paletteText,
        contentPadding: EdgeInsets.only(left: 16 + indent, right: 12),
        minLeadingWidth: 18,
        horizontalTitleGap: 10,
        leading: SizedBox.square(dimension: 18, child: Center(child: icon)),
        title: Text(title, maxLines: 1, overflow: TextOverflow.ellipsis),
        trailing: count > 0 ? Text('$count') : null,
        onTap: () {
          onTap();
          closeDrawer();
        },
        onLongPress: onMenu,
      ),
    );
    final categories = <String, List<Map<String, dynamic>>>{};
    for (final feed in _feeds) {
      categories.putIfAbsent(feed['category'], () => []).add(feed);
    }
    return ListView(
      children: [
        row(
          const Icon(Icons.inbox_outlined, size: 18),
          'All articles',
          _unread,
          _feed == null && _category == null && _show != 'starred',
          () => _scope(),
        ),
        row(
          const Icon(Icons.star_border, size: 18),
          'Starred',
          _starred,
          _show == 'starred',
          () => _scope(show: 'starred'),
        ),
        for (final entry in categories.entries) ...[
          if (entry.key.isNotEmpty)
            row(
              const Icon(Icons.folder_outlined, size: 18),
              entry.key,
              entry.value.fold(0, (n, f) => n + (f['unread'] as int)),
              _category == entry.key,
              () => _scope(category: entry.key),
            ),
          for (final feed in entry.value)
            row(
              _feedIcon(feed['id']),
              feed['title'],
              feed['unread'],
              _feed == feed['id'],
              () => _scope(feed: feed['id']),
              indent: entry.key.isEmpty ? 0 : 16,
              onMenu: () => _feedMenu(feed),
            ),
        ],
        row(const Icon(Icons.add, size: 18), 'Add a feed', 0, false, () {
          WidgetsBinding.instance.addPostFrameCallback((_) => _addFeed());
        }),
      ],
    );
  }

  /// A feed's icon from the server, or a generic one.
  Widget _feedIcon(String? id, {double size = 18}) {
    final String icon =
        (_feeds.where((f) => f['id'] == id).firstOrNull ?? const {})['icon'] ??
        '';
    return icon.isEmpty
        ? Icon(Icons.rss_feed, size: size, color: paletteDim)
        : WebPicture(icon, size: size);
  }

  List<String> get _categories => {
    for (final f in _feeds)
      if ('${f['category']}'.isNotEmpty) f['category'] as String,
  }.toList();

  /// Subscribes to a feed by its address or its site's.
  Future<void> _addFeed() async {
    final url = TextEditingController();
    final categories = _categories;
    var category = categories.firstOrNull ?? '';
    final added = await showDialog<bool>(
      context: context,
      builder: (context) => StatefulBuilder(
        builder: (context, setState) => AlertDialog(
          title: const Text('Add a feed'),
          content: SizedBox(
            width: 420,
            child: Column(
              mainAxisSize: MainAxisSize.min,
              crossAxisAlignment: CrossAxisAlignment.stretch,
              children: [
                TextField(
                  controller: url,
                  autofocus: true,
                  keyboardType: TextInputType.url,
                  autocorrect: false,
                  decoration: const InputDecoration(
                    labelText: 'Feed or website address',
                  ),
                  onSubmitted: (_) => Navigator.pop(context, true),
                ),
                if (categories.isNotEmpty) ...[
                  const SizedBox(height: 12),
                  DropdownButtonFormField<String>(
                    initialValue: category,
                    decoration: const InputDecoration(labelText: 'Category'),
                    items: [
                      for (final c in categories)
                        DropdownMenuItem(value: c, child: Text(c)),
                    ],
                    onChanged: (c) => category = c ?? category,
                  ),
                ],
              ],
            ),
          ),
          actions: [
            TextButton(
              onPressed: () => Navigator.pop(context, false),
              child: const Text('Cancel'),
            ),
            FilledButton(
              onPressed: () => Navigator.pop(context, true),
              child: const Text('Add'),
            ),
          ],
        ),
      ),
    );
    if (added != true || url.text.trim().isEmpty || !mounted) return;
    toast(context, 'Adding…');
    try {
      final feed = await core('feeds_subscribe', {
        'url': url.text,
        'category': category,
      });
      if (mounted) toast(context, 'Added ${feed['title'] ?? 'the feed'}');
      await sync();
      if (mounted) _scope(feed: feed['id']);
    } catch (e) {
      if (mounted) toast(context, 'Could not add the feed: $e');
    }
  }

  /// What can be done with one feed: full text, rename, move, mark read,
  /// unsubscribe. Changes go to the server.
  Future<void> _feedMenu(Map<String, dynamic> feed) async {
    final String id = feed['id'], title = feed['title'];
    final key = 'fulltext:$id';
    var full = (await getSetting(key)) == '1';
    if (!mounted) return;
    final action = await showModalBottomSheet<String>(
      context: context,
      showDragHandle: true,
      isScrollControlled: true,
      constraints: const BoxConstraints(maxWidth: 560),
      builder: (context) => StatefulBuilder(
        builder: (context, setState) => SingleChildScrollView(
          padding: const EdgeInsets.fromLTRB(16, 0, 16, 16),
          child: Column(
            crossAxisAlignment: CrossAxisAlignment.start,
            mainAxisSize: MainAxisSize.min,
            children: [
              Row(
                children: [
                  _feedIcon(id, size: 24),
                  const SizedBox(width: 12),
                  Expanded(
                    child: Text(
                      title,
                      style: Theme.of(context).textTheme.titleLarge,
                    ),
                  ),
                ],
              ),
              if ('${feed['site']}'.isNotEmpty)
                Text(
                  Uri.tryParse(feed['site'])?.host ?? feed['site'],
                  style: const TextStyle(color: paletteDim),
                ),
              const SizedBox(height: 8),
              SwitchListTile(
                contentPadding: EdgeInsets.zero,
                title: const Text('Always load the full text'),
                subtitle: const Text(
                  'For feeds that only send a summary; also kept for reading offline.',
                ),
                value: full,
                onChanged: (on) {
                  setState(() => full = on);
                  setSetting(key, on ? '1' : '0');
                },
              ),
              const SizedBox(height: 8),
              Wrap(
                spacing: 8,
                runSpacing: 8,
                children: [
                  OutlinedButton(
                    onPressed: () => Navigator.pop(context, 'rename'),
                    child: const Text('Rename'),
                  ),
                  OutlinedButton(
                    onPressed: () => Navigator.pop(context, 'move'),
                    child: const Text('Move to category'),
                  ),
                  OutlinedButton(
                    onPressed: () => Navigator.pop(context, 'read'),
                    child: const Text('Mark all read'),
                  ),
                  OutlinedButton(
                    onPressed: () => Navigator.pop(context, 'unsubscribe'),
                    child: const Text('Unsubscribe'),
                  ),
                ],
              ),
            ],
          ),
        ),
      ),
    );
    if (!mounted || action == null) return;
    Future<void> edit(Map<String, Object?> change, String done) async {
      try {
        await core('feed_edit', {'id': id, ...change});
        if (mounted) toast(context, done);
      } catch (e) {
        if (mounted) toast(context, 'Not changed: $e');
      }
      await reload();
    }

    switch (action) {
      case 'rename':
        final name = await askText(context, 'Rename', initial: title);
        if (name != null && name.trim().isNotEmpty && name.trim() != title) {
          await edit({'title': name.trim()}, 'Renamed');
        }
      case 'move':
        final category = await _pickCategory(feed['category']);
        if (category != null && category != feed['category']) {
          await edit({'category': category}, 'Moved to $category');
        }
      case 'read':
        _scope(feed: id);
        await _readAll();
      case 'unsubscribe':
        final sure = await showDialog<bool>(
          context: context,
          builder: (context) => AlertDialog(
            content: Text(
              'Unsubscribe from “$title”? FreshRSS deletes its articles. Highlights and notes are kept.',
            ),
            actions: [
              TextButton(
                onPressed: () => Navigator.pop(context, false),
                child: const Text('Cancel'),
              ),
              FilledButton(
                onPressed: () => Navigator.pop(context, true),
                child: const Text('Unsubscribe'),
              ),
            ],
          ),
        );
        if (sure != true) return;
        try {
          await core('feed_unsubscribe', {'id': id});
          if (_feed == id) _scope();
        } catch (e) {
          if (mounted) toast(context, 'Not unsubscribed: $e');
        }
        await reload();
    }
  }

  /// An existing category, or a new one typed in.
  Future<String?> _pickCategory(String current) async {
    final choice = await showDialog<String>(
      context: context,
      builder: (context) => SimpleDialog(
        title: const Text('Move to category'),
        children: [
          for (final c in _categories)
            SimpleDialogOption(
              onPressed: () => Navigator.pop(context, c),
              child: Text(c == current ? '$c  ✓' : c),
            ),
          SimpleDialogOption(
            onPressed: () => Navigator.pop(context, '\u0000new'),
            child: const Text('New category…'),
          ),
        ],
      ),
    );
    if (choice != '\u0000new' || !mounted) return choice;
    final name = await askText(context, 'New category', action: 'Move');
    return name == null || name.trim().isEmpty ? null : name.trim();
  }

  Widget _row(BuildContext context, int i) {
    final a = _articles[i];
    final bool read = a['read'], starred = a['starred'];
    final selected = i == _selected && showsFocus;
    final color = read ? paletteDim : paletteText;
    return Dismissible(
      key: ValueKey(a['id']),
      confirmDismiss: (direction) async {
        direction == DismissDirection.startToEnd
            ? _mark(a, read: !read)
            : _mark(a, starred: !starred);
        return false;
      },
      background: Container(
        color: paletteAccent,
        alignment: Alignment.centerLeft,
        padding: const EdgeInsets.all(16),
        child: Icon(read ? Icons.mark_email_unread_outlined : Icons.done),
      ),
      secondaryBackground: Container(
        color: paletteAccent,
        alignment: Alignment.centerRight,
        padding: const EdgeInsets.all(16),
        child: Icon(starred ? Icons.star_border : Icons.star),
      ),
      child: Material(
        color: selected ? paletteAccent : Colors.transparent,
        child: InkWell(
          onTap: () => _open(i),
          child: Container(
            height: _rowHeight,
            padding: const EdgeInsets.symmetric(horizontal: 14, vertical: 8),
            decoration: const BoxDecoration(
              border: Border(bottom: BorderSide(color: paletteLine)),
            ),
            child: Row(
              children: [
                Expanded(
                  // A title too long for one line takes two, and the
                  // excerpt one.
                  child: LayoutBuilder(
                    builder: (context, constraints) {
                      final style = TextStyle(
                        fontWeight: read ? FontWeight.normal : FontWeight.bold,
                        color: color,
                        fontSize: 15,
                      );
                      final measure = TextPainter(
                        text: TextSpan(text: a['title'], style: style),
                        maxLines: 1,
                        textDirection: TextDirection.ltr,
                        textScaler: MediaQuery.textScalerOf(context),
                      )..layout(maxWidth: constraints.maxWidth);
                      final long = measure.didExceedMaxLines;
                      measure.dispose();
                      return Column(
                        crossAxisAlignment: CrossAxisAlignment.start,
                        children: [
                          Text(
                            a['title'],
                            maxLines: long ? 2 : 1,
                            overflow: TextOverflow.ellipsis,
                            style: style.copyWith(height: 1.2),
                          ),
                          Row(
                            children: [
                              _feedIcon(a['feed'], size: 14),
                              const SizedBox(width: 6),
                              Flexible(
                                child: Text(
                                  '${a['feedTitle']} · ${_ago(a['published'])}',
                                  maxLines: 1,
                                  overflow: TextOverflow.ellipsis,
                                  style: TextStyle(
                                    fontSize: 12,
                                    color: selected ? paletteText : paletteDim,
                                  ),
                                ),
                              ),
                              if (starred)
                                const Padding(
                                  padding: EdgeInsets.only(left: 6),
                                  child: Icon(Icons.star, size: 14),
                                ),
                            ],
                          ),
                          const SizedBox(height: 2),
                          Expanded(
                            child: Text(
                              a['excerpt'],
                              maxLines: long ? 1 : 2,
                              overflow: TextOverflow.ellipsis,
                              style: TextStyle(
                                fontSize: 13,
                                color: selected ? paletteText : paletteDim,
                                height: 1.25,
                              ),
                            ),
                          ),
                        ],
                      );
                    },
                  ),
                ),
                if ('${a['thumb'] ?? ''}'.isNotEmpty)
                  Padding(
                    padding: const EdgeInsets.only(left: 12),
                    child: WebPicture(a['thumb'], size: 68),
                  ),
              ],
            ),
          ),
        ),
      ),
    );
  }

  @override
  Widget build(BuildContext context) {
    if (_signedIn == null) return const SizedBox();
    if (_signedIn == false) {
      return Center(
        child: SingleChildScrollView(
          padding: const EdgeInsets.all(24),
          child: ConstrainedBox(
            constraints: const BoxConstraints(maxWidth: 420),
            child: FeedsSignIn(onDone: _start),
          ),
        ),
      );
    }
    return LayoutBuilder(
      builder: (context, constraints) {
        final wide = constraints.maxWidth >= 760;
        final title = _show == 'starred'
            ? 'Starred'
            : _feed != null
            ? ((_feeds.where((f) => f['id'] == _feed).firstOrNull ??
                      const {})['title'] ??
                  'Feed')
            : (_category ?? 'All articles');
        final list = Column(
          children: [
            Padding(
              padding: const EdgeInsets.fromLTRB(4, 8, 8, 4),
              child: Row(
                children: [
                  if (!wide)
                    Builder(
                      builder: (context) => IconButton(
                        tooltip: 'Feeds',
                        onPressed: () => Scaffold.of(context).openDrawer(),
                        icon: const Icon(Icons.menu),
                      ),
                    ),
                  const SizedBox(width: 8),
                  Expanded(
                    child: Align(
                      alignment: Alignment.centerLeft,
                      // A feed's title opens what can be done with it.
                      child: Builder(
                        builder: (context) {
                          final feed = _feeds
                              .where((f) => f['id'] == _feed)
                              .firstOrNull;
                          final text = Text(
                            title,
                            maxLines: 1,
                            overflow: TextOverflow.ellipsis,
                            style: Theme.of(context).textTheme.titleMedium,
                          );
                          if (feed == null || _show == 'starred') return text;
                          return TextButton.icon(
                            onPressed: () => _feedMenu(feed),
                            iconAlignment: IconAlignment.end,
                            icon: const Icon(Icons.expand_more),
                            label: text,
                          );
                        },
                      ),
                    ),
                  ),
                  if (_show != 'starred')
                    SegmentedButton<String>(
                      showSelectedIcon: false,
                      segments: const [
                        ButtonSegment(value: 'unread', label: Text('Unread')),
                        ButtonSegment(value: 'all', label: Text('All')),
                      ],
                      selected: {_show},
                      onSelectionChanged: (s) => _scope(
                        feed: _feed,
                        category: _category,
                        show: s.first,
                      ),
                    ),
                  IconButton(
                    tooltip: 'Mark all read (Shift+A)',
                    onPressed: _readAll,
                    icon: const Icon(Icons.done_all),
                  ),
                  _syncing
                      ? const Padding(
                          padding: EdgeInsets.all(12),
                          child: SizedBox.square(
                            dimension: 20,
                            child: CircularProgressIndicator(strokeWidth: 2),
                          ),
                        )
                      : IconButton(
                          tooltip: 'Sync (r)',
                          onPressed: sync,
                          icon: const Icon(Icons.sync),
                        ),
                ],
              ),
            ),
            Padding(
              padding: const EdgeInsets.fromLTRB(12, 0, 12, 8),
              child: TextField(
                controller: _query,
                focusNode: _searchFocus,
                decoration: const InputDecoration(
                  hintText: 'Search articles',
                  prefixIcon: Icon(Icons.search),
                  isDense: true,
                ),
                onChanged: (_) => _loadArticles(),
              ),
            ),
            if (_syncError != null || _pending > 0)
              Padding(
                padding: const EdgeInsets.fromLTRB(14, 0, 14, 6),
                child: Align(
                  alignment: Alignment.centerLeft,
                  child: Text(
                    [
                      if (_syncError != null) 'Not synced: $_syncError.',
                      if (_pending > 0) '$_pending changes waiting to sync.',
                    ].join(' '),
                    style: const TextStyle(fontSize: 12, color: paletteDim),
                  ),
                ),
              ),
            const Divider(height: 1),
            Expanded(
              child: _articles.isEmpty
                  ? Center(
                      child: Text(
                        _show == 'unread' ? 'Nothing unread.' : 'No articles.',
                        style: const TextStyle(color: paletteDim),
                      ),
                    )
                  : RefreshIndicator(
                      onRefresh: sync,
                      child: ListView.builder(
                        controller: _scroll,
                        itemExtent: _rowHeight,
                        itemCount: _articles.length,
                        itemBuilder: _row,
                      ),
                    ),
            ),
          ],
        );
        if (!wide) {
          return Scaffold(
            drawer: Drawer(
              child: SafeArea(child: Builder(builder: _sidebar)),
            ),
            body: list,
          );
        }
        return Row(
          children: [
            SizedBox(width: 270, child: _sidebar(context)),
            const VerticalDivider(width: borderWidth, thickness: borderWidth),
            Expanded(child: list),
          ],
        );
      },
    );
  }
}

/// The FreshRSS account form, used on the Feeds page and in Settings.
class FeedsSignIn extends StatefulWidget {
  final VoidCallback onDone;
  const FeedsSignIn({super.key, required this.onDone});

  @override
  State<FeedsSignIn> createState() => _FeedsSignInState();
}

class _FeedsSignInState extends State<FeedsSignIn> {
  final _url = TextEditingController(),
      _user = TextEditingController(),
      _password = TextEditingController();
  bool _busy = false;
  String? _error;

  Future<void> _submit() async {
    setState(() {
      _busy = true;
      _error = null;
    });
    try {
      await core('feeds_login', {
        'url': _url.text,
        'user': _user.text.trim(),
        'password': _password.text,
      });
      widget.onDone();
    } catch (e) {
      if (mounted) setState(() => _error = '$e');
    }
    if (mounted) setState(() => _busy = false);
  }

  @override
  Widget build(BuildContext context) => AutofillGroup(
    child: Column(
      mainAxisSize: MainAxisSize.min,
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: [
        Text(
          'Sign in to FreshRSS',
          style: Theme.of(context).textTheme.titleLarge,
        ),
        const SizedBox(height: 4),
        const Text(
          'Use the API password from FreshRSS → Settings → Profile, with “Allow API access” on under Authentication.',
          style: TextStyle(color: paletteDim),
        ),
        const SizedBox(height: 16),
        TextField(
          controller: _url,
          decoration: const InputDecoration(labelText: 'Server address'),
          keyboardType: TextInputType.url,
          autocorrect: false,
        ),
        const SizedBox(height: 12),
        TextField(
          controller: _user,
          decoration: const InputDecoration(labelText: 'User name'),
          autocorrect: false,
          autofillHints: const [AutofillHints.username],
        ),
        const SizedBox(height: 12),
        TextField(
          controller: _password,
          decoration: const InputDecoration(labelText: 'API password'),
          obscureText: true,
          autofillHints: const [AutofillHints.password],
          onSubmitted: (_) => _submit(),
        ),
        if (_error != null)
          Padding(
            padding: const EdgeInsets.only(top: 12),
            child: Text(_error!, style: const TextStyle(color: paletteUrgent)),
          ),
        const SizedBox(height: 16),
        FilledButton(
          onPressed: _busy ? null : _submit,
          child: Text(_busy ? 'Signing in…' : 'Sign in'),
        ),
      ],
    ),
  );
}

/// One article in the reflowable reader, with the list's neighbours a key away.
class ArticleReader extends StatefulWidget {
  final List<Map<String, dynamic>> articles;
  final int index;
  const ArticleReader({super.key, required this.articles, required this.index});

  @override
  State<ArticleReader> createState() => _ArticleReaderState();
}

class _ArticleReaderState extends State<ArticleReader> {
  late int _index = widget.index;
  Map<String, dynamic>? _article;
  bool _full = false;
  int _loadRun = 0;
  String? _error;

  Map<String, dynamic> get _row => widget.articles[_index];

  @override
  void initState() {
    super.initState();
    _load();
  }

  Future<void> _load({bool? full}) async {
    final run = ++_loadRun;
    final row = _row;
    try {
      // A feed set to "always full text" opens that way.
      full ??= (await getSetting('fulltext:${row['feed']}')) == '1';
      final article = await core('article', {'id': row['id'], 'full': full});
      if (!mounted || run != _loadRun) return;
      setState(() {
        _article = article;
        _full = full! && article['error'] == null;
        _error = null;
      });
      if (article['error'] != null) {
        toast(context, 'Full text: ${article['error']}');
      }
      // The stored article is the truth; the row may be stale or, from
      // search, only know the id.
      row['starred'] = article['starred'];
      row['feed'] = article['feed'];
      if (article['read'] != true) {
        row['read'] = true;
        await core('article_mark', {
          'ids': [row['id']],
          'read': true,
        });
        pushChanges();
      }
    } catch (e) {
      if (mounted && run == _loadRun) setState(() => _error = '$e');
    }
  }

  void _step(int by) {
    final next = _index + by;
    if (next < 0 || next >= widget.articles.length) {
      return toast(
        context,
        by > 0
            ? 'No more articles in this list.'
            : 'This is the first article.',
      );
    }
    setState(() {
      _index = next;
      _article = null;
    });
    _load();
  }

  void _star() {
    final starred = !(_row['starred'] as bool);
    setState(() => _row['starred'] = starred);
    core('article_mark', {
      'ids': [_row['id']],
      'starred': starred,
    }).then((_) => pushChanges());
  }

  void _unread() {
    _row['read'] = false;
    core('article_mark', {
      'ids': [_row['id']],
      'read': false,
    }).then((_) => pushChanges());
    Navigator.pop(context);
  }

  void _browser() {
    final url = _article?['url'] as String? ?? '';
    if (url.isNotEmpty) {
      launchUrl(Uri.parse(url), mode: LaunchMode.externalApplication);
    }
  }

  void _copyLink() {
    final url = _article?['url'] as String? ?? '';
    if (url.isEmpty) return;
    Clipboard.setData(ClipboardData(text: url));
    toast(context, 'Link copied');
  }

  @override
  Widget build(BuildContext context) {
    final a = _article;
    if (a == null) {
      // Full text from a slow site can take a while: keep a way back.
      void close() => Navigator.maybePop(context);
      return CallbackShortcuts(
        bindings: {
          const SingleActivator(LogicalKeyboardKey.escape): close,
          const SingleActivator(LogicalKeyboardKey.keyQ): close,
        },
        child: Focus(
          autofocus: true,
          child: Scaffold(
            backgroundColor: prefs.paper,
            appBar: AppBar(
              title: Text(
                '${_row['title'] ?? ''}',
                maxLines: 1,
                overflow: TextOverflow.ellipsis,
              ),
            ),
            body: Center(
              child: _error == null
                  ? const CircularProgressIndicator()
                  : Text(_error!),
            ),
          ),
        ),
      );
    }
    // The heading and byline are part of the text, so they scroll with it.
    final chapter = Chapter({
      'blocks': [
        {
          'k': 'h2',
          's': [
            {'t': a['title']},
          ],
        },
        {
          'k': 'p',
          'q': true,
          's': [
            {
              't': [
                a['feedTitle'],
                a['author'],
                _ago(a['published']),
              ].where((s) => '$s'.isNotEmpty).join(' · '),
            },
          ],
        },
        ...a['chapter']['blocks'],
      ],
      'anchors': a['chapter']['anchors'],
    });
    return FlowReader(
      key: ValueKey('${a['id']} $_full'),
      source: ArticleSource(a['id'], a['title'], chapter),
      scroll: true,
      actions: [
        ReaderAction(
          Icons.keyboard_arrow_up,
          'Previous article',
          () => _step(-1),
        ),
        ReaderAction(Icons.keyboard_arrow_down, 'Next article', () => _step(1)),
        ReaderAction(
          Icons.star_border,
          'Star',
          _star,
          selectedIcon: Icons.star,
          selected: _row['starred'] == true,
        ),
        ReaderAction(
          Icons.article_outlined,
          'Full text from the site',
          () => _load(full: !_full),
          selectedIcon: Icons.article,
          selected: _full,
        ),
        ReaderAction(Icons.open_in_browser, 'Open in the browser', _browser),
        ReaderAction(Icons.link, 'Copy the link', _copyLink),
      ],
      // Space at the end of an article goes on to the next one.
      beyond: (step) {
        if (step > 0) _step(1);
      },
      keys: {
        LogicalKeyboardKey.keyN: () => _step(1),
        LogicalKeyboardKey.keyP: () => _step(-1),
        LogicalKeyboardKey.keyF: () => _load(full: !_full),
        LogicalKeyboardKey.keyO: _browser,
        LogicalKeyboardKey.keyA: _star,
        LogicalKeyboardKey.keyU: _unread,
        LogicalKeyboardKey.keyY: _copyLink,
      },
      keyHelp: const [
        ('n  p', 'Next / previous article'),
        ('f', 'Full text from the site'),
        ('o', 'Open in the browser'),
        ('a', 'Star'),
        ('u', 'Keep unread and close'),
        ('y', 'Copy the link'),
        ('Space at the end', 'Next article'),
      ],
    );
  }
}
