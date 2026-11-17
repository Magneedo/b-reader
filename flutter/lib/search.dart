import 'dart:async';

import 'package:flutter/material.dart';

import 'bridge.dart';
import 'feeds.dart';
import 'library.dart';
import 'reader/common.dart';
import 'theme.dart';

/// Search across everything kept on the device: articles, book details and
/// the text of books that have been opened.
class SearchPage extends StatefulWidget {
  const SearchPage({super.key});

  @override
  State<SearchPage> createState() => SearchPageState();
}

class SearchPageState extends State<SearchPage> {
  final _query = TextEditingController();
  final _focus = FocusNode();
  List<Map<String, dynamic>> _results = [];
  Timer? _typing;

  void focusSearch() => _focus.requestFocus();

  void _changed(String q) {
    _typing?.cancel();
    _typing = Timer(const Duration(milliseconds: 150), () async {
      final found = (await core('search', {'q': q}) as List)
          .cast<Map<String, dynamic>>();
      if (mounted && q == _query.text) setState(() => _results = found);
    });
  }

  Future<void> _open(Map<String, dynamic> r) async {
    final String doc = r['doc'], part = r['part'];
    final id = int.parse(doc.substring(1));
    if (doc.startsWith('a')) {
      // Its real state and feed: the star, read and full-text choices use them.
      final Map<String, dynamic> stored;
      try {
        stored = await core('article', {'id': id});
      } catch (e) {
        if (mounted) toast(context, e);
        return;
      }
      if (!mounted) return;
      final article = <String, dynamic>{
        'id': id,
        'feed': stored['feed'],
        'read': stored['read'],
        'starred': stored['starred'],
      };
      await Navigator.push(
        context,
        MaterialPageRoute(
          builder: (_) => ArticleReader(articles: [article], index: 0),
        ),
      );
    } else {
      // A match in a chapter opens the book there.
      await openBook(
        context,
        id,
        position: part.isEmpty
            ? null
            : {'c': int.parse(part) - 1, 'b': 0, 'o': 0},
      );
    }
  }

  @override
  Widget build(BuildContext context) => Column(
    children: [
      Padding(
        padding: const EdgeInsets.all(12),
        child: TextField(
          controller: _query,
          focusNode: _focus,
          decoration: const InputDecoration(
            hintText: 'Search articles and books',
            prefixIcon: Icon(Icons.search),
            isDense: true,
          ),
          onChanged: _changed,
        ),
      ),
      Expanded(
        child: _results.isEmpty
            ? Center(
                child: Text(
                  _query.text.isEmpty
                      ? 'Searches articles, book details and the text of books you have opened.'
                      : 'No matches.',
                  textAlign: TextAlign.center,
                  style: const TextStyle(color: paletteDim),
                ),
              )
            : ListView.builder(
                itemCount: _results.length,
                itemBuilder: (context, i) {
                  final r = _results[i];
                  final book = (r['doc'] as String).startsWith('b');
                  return ListTile(
                    leading: Icon(
                      book ? Icons.menu_book_outlined : Icons.rss_feed,
                    ),
                    title: Text(
                      book && r['part'] != ''
                          ? '${r['title']} · part ${r['part']}'
                          : r['title'],
                      maxLines: 1,
                      overflow: TextOverflow.ellipsis,
                    ),
                    subtitle: Text(
                      (r['snippet'] as String).replaceAll('\n', ' '),
                      maxLines: 2,
                      overflow: TextOverflow.ellipsis,
                    ),
                    onTap: () => _open(r),
                  );
                },
              ),
      ),
    ],
  );
}
