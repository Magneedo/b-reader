import 'dart:async';
import 'dart:convert';
import 'dart:io';

import 'package:file_picker/file_picker.dart';
import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import 'package:path_provider/path_provider.dart';

import 'bridge.dart';
import 'reader/common.dart';
import 'reader/flow.dart';
import 'reader/paged.dart';
import 'theme.dart';

/// Opens a downloaded book in the reader for its format. `position`
/// overrides the saved place (search results use it).
Future<void> openBook(
  BuildContext context,
  int id, {
  Map<String, dynamic>? position,
}) async {
  final Map<String, dynamic> info;
  try {
    info = await core('book_open', {'id': id});
  } catch (e) {
    if (context.mounted) toast(context, e);
    return;
  }
  if (!context.mounted) return;
  void save(Map<String, Object?> at, double progress) => core('book_position', {
    'id': id,
    'position': jsonEncode(at),
    'progress': progress,
  });
  final saved = info['position'] as String?;
  if (info['engine'] == 'flow') {
    final source = BookSource(info);
    await Navigator.push(
      context,
      MaterialPageRoute(
        builder: (_) => FlowReader(
          source: source,
          position: position ?? (saved == null ? null : jsonDecode(saved)),
          onPosition: save,
        ),
      ),
    );
    source.close();
  } else {
    if (position != null) info['position'] = jsonEncode(position);
    await Navigator.push(
      context,
      MaterialPageRoute(
        builder: (_) => PagedReader(info: info, onPosition: save),
      ),
    );
  }
}

final _covers = <int, Future<Uint8List?>>{};
final _coverRetry = <int, DateTime>{};
Future<Uint8List?> _cover(int id) {
  if (_coverRetry[id]?.isBefore(DateTime.now()) ?? false) {
    _covers.remove(id);
    _coverRetry.remove(id);
  }
  final cached = _covers.remove(id);
  final result =
      cached ??
      core('book_cover', {
        'id': id,
      }).then<Uint8List?>((b) => b as Uint8List).catchError((_) {
        if (_covers.containsKey(id)) {
          _coverRetry[id] = DateTime.now().add(const Duration(seconds: 30));
        }
        return null;
      });
  _covers[id] = result;
  while (_covers.length > 64) {
    final oldest = _covers.keys.first;
    _covers.remove(oldest);
    _coverRetry.remove(oldest);
  }
  return result;
}

class LibraryPage extends StatefulWidget {
  const LibraryPage({super.key});

  @override
  State<LibraryPage> createState() => LibraryPageState();
}

class LibraryPageState extends State<LibraryPage> {
  List<Map<String, dynamic>> _books = [];
  String _show = 'all', _sort = 'recent';
  final _query = TextEditingController();
  final _searchFocus = FocusNode();
  bool _syncing = false;
  int _loadRun = 0;

  /// Fraction received of each running download.
  final _downloads = <int, double>{};

  @override
  void initState() {
    super.initState();
    load();
    sync(quiet: true);
  }

  Future<void> load() async {
    final run = ++_loadRun;
    final books = await core('books', {
      'show': _show,
      'sort': _sort,
      'q': _query.text,
    });
    if (mounted && run == _loadRun) {
      setState(() => _books = (books as List).cast());
    }
  }

  /// Copies the server's catalog. Quiet: at launch, when no server may be set.
  Future<void> sync({bool quiet = false}) async {
    if (_syncing) return;
    if (((await getSetting('opds_url')) ?? '').isEmpty) {
      if (!quiet && mounted) {
        toast(context, 'Set the book server in Settings first.');
      }
      return;
    }
    setState(() => _syncing = true);
    try {
      final result = await core('library_sync');
      if (!quiet && mounted) {
        toast(
          context,
          "${result['books']} books${result['partial'] == true ? ' (partial sync; saved entries kept)' : ' on the server'}",
        );
      }
    } catch (e) {
      if (!quiet && mounted) toast(context, 'Library sync failed: $e');
    }
    if (mounted) setState(() => _syncing = false);
    load();
  }

  Future<void> _download(Map<String, dynamic> book) async {
    final int id = book['id'];
    if (_downloads.containsKey(id)) return;
    setState(() => _downloads[id] = 0);
    final poll = Timer.periodic(const Duration(milliseconds: 250), (_) async {
      final p = await core('book_progress', {'id': id});
      if (p != null && mounted && _downloads.containsKey(id)) {
        setState(
          () => _downloads[id] = p['total'] > 0 ? p['got'] / p['total'] : 0,
        );
      }
    });
    try {
      await core('book_download', {'id': id});
    } catch (e) {
      if (mounted) toast(context, 'Download failed: $e');
    }
    poll.cancel();
    _downloads.remove(id);
    await load();
  }

  Future<void> _open(Map<String, dynamic> book) async {
    if (book['downloaded'] != true) {
      await _download(book);
      if (!mounted ||
          _books
              .where((b) => b['id'] == book['id'] && b['downloaded'] == true)
              .isEmpty) {
        return;
      }
    }
    await openBook(context, book['id']);
    load();
  }

  Future<void> _add({bool folder = false}) async {
    final paths = <String>[];
    if (folder) {
      final dir = await FilePicker.platform.getDirectoryPath(
        dialogTitle: 'Add a folder of pictures as a comic',
      );
      if (dir != null) paths.add(dir);
    } else {
      final picked = await FilePicker.platform.pickFiles(allowMultiple: true);
      for (final file in picked?.files ?? const <PlatformFile>[]) {
        if (file.path == null) continue;
        if (Platform.isIOS) {
          // The picker hands over a temporary copy; keep it with the app's data.
          final dir = Directory(
            '${(await getApplicationSupportDirectory()).path}/imported',
          )..createSync(recursive: true);
          final destination = await dir.createTemp('book-');
          paths.add(
            (await File(
              file.path!,
            ).copy('${destination.path}/${file.name}')).path,
          );
        } else {
          paths.add(file.path!);
        }
      }
    }
    int? last;
    for (final path in paths) {
      try {
        last = (await core('book_import', {'path': path}))['id'];
      } catch (e) {
        if (mounted) toast(context, '${path.split('/').last}: $e');
      }
    }
    await load();
    if (paths.length == 1 && last != null && mounted) {
      await openBook(context, last);
      load();
    }
  }

  Future<void> _menu(Map<String, dynamic> book) async {
    final downloaded = book['downloaded'] == true,
        remote = book['remote'] == true,
        finished = book['finished'] == true;
    final double progress = (book['progress'] as num).toDouble();
    final int opened = book['opened'];
    final action = await showModalBottomSheet<String>(
      context: context,
      showDragHandle: true,
      isScrollControlled: true,
      constraints: const BoxConstraints(maxWidth: 560),
      builder: (context) => SingleChildScrollView(
        padding: const EdgeInsets.fromLTRB(16, 0, 16, 16),
        child: Column(
          crossAxisAlignment: CrossAxisAlignment.start,
          mainAxisSize: MainAxisSize.min,
          children: [
            Text(book['title'], style: Theme.of(context).textTheme.titleLarge),
            Text(
              [
                book['author'],
                book['series'],
                if (book['format'] != null)
                  (book['format'] as String).toUpperCase(),
              ].where((s) => '$s'.isNotEmpty).join(' · '),
              style: const TextStyle(color: paletteDim),
            ),
            if (finished || opened > 0)
              Text(
                [
                  finished ? 'Finished' : '${(progress * 100).floor()}% read',
                  if (opened > 0) 'last opened ${_when(opened)}',
                ].join(' · '),
                style: const TextStyle(color: paletteDim),
              ),
            if ('${book['description']}'.isNotEmpty)
              Padding(
                padding: const EdgeInsets.only(top: 12),
                child: Text(book['description']),
              ),
            const SizedBox(height: 12),
            Wrap(
              spacing: 8,
              children: [
                FilledButton(
                  autofocus: true,
                  onPressed: () => Navigator.pop(context, 'open'),
                  child: Text(downloaded ? 'Read' : 'Download and read'),
                ),
                if (!downloaded)
                  OutlinedButton(
                    onPressed: () => Navigator.pop(context, 'download'),
                    child: const Text('Download'),
                  ),
                OutlinedButton(
                  onPressed: () => Navigator.pop(context, 'finished'),
                  child: Text(
                    finished ? 'Mark as not finished' : 'Mark as finished',
                  ),
                ),
                if (downloaded)
                  OutlinedButton(
                    onPressed: () => Navigator.pop(context, 'remove'),
                    child: Text(
                      remote ? 'Remove download' : 'Remove from library',
                    ),
                  ),
              ],
            ),
          ],
        ),
      ),
    );
    switch (action) {
      case 'open':
        await _open(book);
      case 'download':
        await _download(book);
      case 'finished':
        await core('book_finished', {'id': book['id'], 'finished': !finished});
        await load();
      case 'remove':
        if (!remote && !await _sureToRemove(book)) return;
        await core('book_remove', {'id': book['id']});
        _covers.remove(book['id']);
        await load();
    }
  }

  /// A local book leaves the library only when asked twice: on iOS its
  /// file is B-Reader's own copy and goes with it.
  Future<bool> _sureToRemove(Map<String, dynamic> book) async {
    final sure = await showDialog<bool>(
      context: context,
      builder: (context) => AlertDialog(
        content: Text(
          Platform.isIOS
              ? 'Remove “${book['title']}” from the library? B-Reader deletes its copy of the file.'
              : 'Remove “${book['title']}” from the library? The file itself is not deleted; its highlights and notes are kept for export.',
        ),
        actions: [
          TextButton(
            onPressed: () => Navigator.pop(context, false),
            child: const Text('Cancel'),
          ),
          FilledButton(
            onPressed: () => Navigator.pop(context, true),
            child: const Text('Remove'),
          ),
        ],
      ),
    );
    return sure == true;
  }

  void focusSearch() => _searchFocus.requestFocus();

  static String _when(int seconds) {
    final then = DateTime.fromMillisecondsSinceEpoch(seconds * 1000);
    final days = DateTime.now().difference(then).inDays;
    if (days == 0) return 'today';
    if (days == 1) return 'yesterday';
    if (days < 30) return '$days days ago';
    return '${then.year}-${'${then.month}'.padLeft(2, '0')}-${'${then.day}'.padLeft(2, '0')}';
  }

  @override
  Widget build(BuildContext context) {
    return Column(
      children: [
        Padding(
          padding: const EdgeInsets.fromLTRB(12, 12, 12, 8),
          child: Wrap(
            spacing: 8,
            runSpacing: 8,
            crossAxisAlignment: WrapCrossAlignment.center,
            children: [
              SizedBox(
                width: 260,
                child: TextField(
                  controller: _query,
                  focusNode: _searchFocus,
                  decoration: const InputDecoration(
                    hintText: 'Search books',
                    prefixIcon: Icon(Icons.search),
                    isDense: true,
                  ),
                  onChanged: (_) => load(),
                ),
              ),
              SegmentedButton<String>(
                showSelectedIcon: false,
                segments: const [
                  ButtonSegment(value: 'all', label: Text('All')),
                  ButtonSegment(value: 'reading', label: Text('Reading')),
                  ButtonSegment(value: 'finished', label: Text('Finished')),
                  ButtonSegment(value: 'downloaded', label: Text('Offline')),
                ],
                selected: {_show},
                onSelectionChanged: (s) {
                  _show = s.first;
                  load();
                },
              ),
              PopupMenuButton<String>(
                tooltip: 'Sort',
                icon: const Icon(Icons.sort),
                initialValue: _sort,
                onSelected: (s) {
                  _sort = s;
                  load();
                },
                itemBuilder: (context) => const [
                  PopupMenuItem(value: 'recent', child: Text('Recently read')),
                  PopupMenuItem(value: 'title', child: Text('Title')),
                  PopupMenuItem(value: 'author', child: Text('Author')),
                  PopupMenuItem(value: 'series', child: Text('Series')),
                ],
              ),
              IconButton(
                tooltip: 'Add files',
                onPressed: _add,
                icon: const Icon(Icons.note_add_outlined),
              ),
              if (!Platform.isIOS)
                IconButton(
                  tooltip: 'Add a folder of pictures as a comic',
                  onPressed: () => _add(folder: true),
                  icon: const Icon(Icons.create_new_folder_outlined),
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
                      tooltip: 'Sync with the book server (r)',
                      onPressed: sync,
                      icon: const Icon(Icons.sync),
                    ),
            ],
          ),
        ),
        Expanded(
          child: _books.isEmpty
              ? Center(
                  child: Text(
                    _query.text.isNotEmpty || _show != 'all'
                        ? 'No books match.'
                        : 'No books yet.\nSet your book server in Settings, or add a file.',
                    textAlign: TextAlign.center,
                    style: const TextStyle(color: paletteDim),
                  ),
                )
              : GridView.builder(
                  padding: const EdgeInsets.fromLTRB(12, 4, 12, 12),
                  gridDelegate: const SliverGridDelegateWithMaxCrossAxisExtent(
                    maxCrossAxisExtent: 170,
                    mainAxisExtent: 300,
                    crossAxisSpacing: 12,
                    mainAxisSpacing: 12,
                  ),
                  itemCount: _books.length,
                  itemBuilder: (context, i) => _BookTile(
                    book: _books[i],
                    download: _downloads[_books[i]['id']],
                    onOpen: () => _open(_books[i]),
                    onMenu: () => _menu(_books[i]),
                  ),
                ),
        ),
      ],
    );
  }
}

class _BookTile extends StatelessWidget {
  final Map<String, dynamic> book;
  final double? download;
  final VoidCallback onOpen, onMenu;
  const _BookTile({
    required this.book,
    required this.download,
    required this.onOpen,
    required this.onMenu,
  });

  @override
  Widget build(BuildContext context) {
    final radius = cornerRadius(context);
    final double progress = (book['progress'] as num).toDouble();
    final finished = book['finished'] == true;
    return CallbackShortcuts(
      bindings: {
        const SingleActivator(LogicalKeyboardKey.keyX): onMenu,
        const SingleActivator(LogicalKeyboardKey.contextMenu): onMenu,
      },
      child: InkWell(
        borderRadius: radius,
        onTap: onOpen,
        onLongPress: onMenu,
        onSecondaryTap: onMenu,
        child: Padding(
          padding: const EdgeInsets.all(6),
          child: Column(
            crossAxisAlignment: CrossAxisAlignment.start,
            children: [
              AspectRatio(
                aspectRatio: 2 / 3,
                child: Container(
                  clipBehavior: Clip.antiAlias,
                  foregroundDecoration: BoxDecoration(
                    borderRadius: radius,
                    border: Border.all(color: paletteLine, width: borderWidth),
                  ),
                  decoration: BoxDecoration(borderRadius: radius),
                  child: Stack(
                    fit: StackFit.expand,
                    children: [
                      FutureBuilder(
                        future: _cover(book['id']),
                        builder: (context, snapshot) => snapshot.data == null
                            ? Center(
                                child: Padding(
                                  padding: const EdgeInsets.all(8),
                                  child: Text(
                                    book['title'],
                                    textAlign: TextAlign.center,
                                    maxLines: 5,
                                    overflow: TextOverflow.ellipsis,
                                    style: const TextStyle(color: paletteDim),
                                  ),
                                ),
                              )
                            : Image.memory(
                                snapshot.data!,
                                fit: BoxFit.cover,
                                gaplessPlayback: true,
                                cacheWidth: 340,
                                errorBuilder: (_, _, _) => const SizedBox(),
                              ),
                      ),
                      if (download != null)
                        ColoredBox(
                          color: paletteBackground.withValues(alpha: 0.7),
                          child: Center(
                            child: CircularProgressIndicator(
                              value: download! > 0 ? download : null,
                            ),
                          ),
                        )
                      else if (book['downloaded'] != true)
                        const Align(
                          alignment: Alignment.topRight,
                          child: Padding(
                            padding: EdgeInsets.all(8),
                            child: CircleAvatar(
                              radius: 14,
                              backgroundColor: paletteBackground,
                              child: Icon(
                                Icons.cloud_download_outlined,
                                size: 16,
                                color: paletteText,
                              ),
                            ),
                          ),
                        ),
                      if (finished)
                        const Align(
                          alignment: Alignment.topLeft,
                          child: Padding(
                            padding: EdgeInsets.all(8),
                            child: CircleAvatar(
                              radius: 14,
                              backgroundColor: paletteAccent,
                              child: Icon(
                                Icons.done,
                                size: 16,
                                color: paletteText,
                              ),
                            ),
                          ),
                        )
                      else if (progress > 0)
                        Align(
                          alignment: Alignment.bottomCenter,
                          child: LinearProgressIndicator(
                            value: progress,
                            minHeight: 4,
                            backgroundColor: paletteLine,
                            color: paletteAccent,
                          ),
                        ),
                    ],
                  ),
                ),
              ),
              const SizedBox(height: 6),
              Text(
                book['title'],
                maxLines: 2,
                overflow: TextOverflow.ellipsis,
                style: const TextStyle(
                  fontWeight: FontWeight.w600,
                  height: 1.2,
                ),
              ),
              Text(
                book['author'],
                maxLines: 1,
                overflow: TextOverflow.ellipsis,
                style: const TextStyle(color: paletteDim, fontSize: 12),
              ),
            ],
          ),
        ),
      ),
    );
  }
}
