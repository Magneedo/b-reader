import 'dart:io';

import 'package:file_picker/file_picker.dart';
import 'package:flutter/material.dart';

import 'bridge.dart';
import 'feeds.dart';
import 'reader/common.dart';
import 'theme.dart';
import 'ui_scale.dart';

class SettingsPage extends StatefulWidget {
  /// Told when an account or server changes, so the other pages reload.
  final VoidCallback onFeedsChanged, onLibraryChanged;
  const SettingsPage({
    super.key,
    required this.onFeedsChanged,
    required this.onLibraryChanged,
  });

  @override
  State<SettingsPage> createState() => SettingsPageState();
}

class SettingsPageState extends State<SettingsPage> {
  String? _feedsUser, _feedsUrl;
  final _opdsUrl = TextEditingController(),
      _opdsUser = TextEditingController(),
      _opdsPassword = TextEditingController();
  String _exportDir = '';
  bool _loaded = false, _syncing = false;

  @override
  void initState() {
    super.initState();
    _load();
  }

  /// The FreshRSS account can change on the Feeds page; Settings asks again
  /// each time it is shown. Unsaved book-server fields stay as typed.
  Future<void> reloadAccount() async {
    await _loadAccount();
    if (mounted) setState(() {});
  }

  Future<void> _loadAccount() async {
    _feedsUser = await getSetting('feeds_user');
    _feedsUrl = (await getSetting('feeds_auth')) == null
        ? null
        : await getSetting('feeds_url');
  }

  Future<void> _load() async {
    await _loadAccount();
    _opdsUrl.text = await getSetting('opds_url') ?? '';
    _opdsUser.text = await getSetting('opds_user') ?? '';
    _opdsPassword.text = await getSetting('opds_password') ?? '';
    _exportDir = await getSetting('export_dir') ?? '';
    if (mounted) setState(() => _loaded = true);
  }

  Future<void> _saveServer() async {
    setState(() => _syncing = true);
    try {
      await setSetting('opds_url', _opdsUrl.text.trim());
      await setSetting('opds_user', _opdsUser.text.trim());
      await setSetting('opds_password', _opdsPassword.text);
      final result = await core('library_sync');
      if (mounted) {
        toast(
          context,
          "${result['books']} books${result['partial'] == true ? ' (partial sync; saved entries kept)' : ' on the server'}",
        );
      }
    } catch (e) {
      if (mounted) toast(context, 'Could not read the catalog: $e');
    } finally {
      if (mounted) setState(() => _syncing = false);
    }
    widget.onLibraryChanged();
  }

  Future<void> _signOut() async {
    final sure = await showDialog<bool>(
      context: context,
      builder: (context) => AlertDialog(
        content: const Text(
          'Sign out of FreshRSS? Cached articles are removed. Highlights and notes are kept for export. Nothing changes on the server.',
        ),
        actions: [
          TextButton(
            onPressed: () => Navigator.pop(context, false),
            child: const Text('Cancel'),
          ),
          FilledButton(
            onPressed: () => Navigator.pop(context, true),
            child: const Text('Sign out'),
          ),
        ],
      ),
    );
    if (sure != true) return;
    await core('feeds_logout');
    await reloadAccount();
    widget.onFeedsChanged();
  }

  Future<void> _pickUiScale() async {
    final value = await showDialog<int>(
      context: context,
      builder: (context) => SimpleDialog(
        title: const Text('UI scale'),
        children: [
          for (final percent in uiScaleSteps)
            SimpleDialogOption(
              onPressed: () => Navigator.pop(context, percent),
              child: Text(
                percent == uiScale.value ? '$percent%  ✓' : '$percent%',
              ),
            ),
        ],
      ),
    );
    if (value != null) await setUiScale(value);
  }

  Future<void> _pickExport() async {
    final dir = await FilePicker.platform.getDirectoryPath(
      dialogTitle: 'Folder for highlight notes',
    );
    if (dir == null) return;
    await setSetting('export_dir', dir);
    setState(() => _exportDir = dir);
    _export();
  }

  Future<void> _export() async {
    try {
      final result = await core('marks_export', {'dir': _exportDir});
      if (mounted) {
        toast(context, '${result['notes']} notes written to $_exportDir');
      }
    } catch (e) {
      if (mounted) toast(context, 'Export failed: $e');
    }
  }

  @override
  Widget build(BuildContext context) {
    if (!_loaded) return const SizedBox();
    Widget section(String title, List<Widget> children) => Card(
      margin: const EdgeInsets.only(bottom: 16),
      child: Padding(
        padding: const EdgeInsets.all(16),
        child: Column(
          crossAxisAlignment: CrossAxisAlignment.stretch,
          children: [
            Text(title, style: Theme.of(context).textTheme.titleMedium),
            const SizedBox(height: 12),
            ...children,
          ],
        ),
      ),
    );
    // A label with its controls beside it, or above them when the card is
    // narrow (a phone, or a large UI scale): nothing runs off the edge.
    Widget setting(Widget label, List<Widget> controls) => LayoutBuilder(
      builder: (context, constraints) {
        final wide = constraints.maxWidth >= 440;
        final wrap = Wrap(
          spacing: 8,
          runSpacing: 8,
          alignment: wide ? WrapAlignment.end : WrapAlignment.start,
          children: controls,
        );
        if (wide) {
          return Row(
            children: [
              Expanded(child: label),
              const SizedBox(width: 8),
              wrap,
            ],
          );
        }
        return Column(
          crossAxisAlignment: CrossAxisAlignment.start,
          children: [label, const SizedBox(height: 8), wrap],
        );
      },
    );
    return Align(
      alignment: Alignment.topCenter,
      child: ConstrainedBox(
        constraints: const BoxConstraints(maxWidth: 640),
        child: ListView(
          padding: const EdgeInsets.all(16),
          children: [
            section('Feeds', [
              if (_feedsUrl == null)
                FeedsSignIn(
                  onDone: () async {
                    await reloadAccount();
                    widget.onFeedsChanged();
                  },
                )
              else ...[
                Text(
                  'Signed in as $_feedsUser at ${Uri.tryParse(_feedsUrl!)?.host ?? _feedsUrl}.',
                ),
                const SizedBox(height: 12),
                Align(
                  alignment: Alignment.centerLeft,
                  child: OutlinedButton(
                    onPressed: _signOut,
                    child: const Text('Sign out'),
                  ),
                ),
              ],
            ]),
            section('Book server', [
              const Text(
                'The address of an OPDS catalog, such as Calibre-Web.',
                style: TextStyle(color: paletteDim),
              ),
              const SizedBox(height: 12),
              TextField(
                controller: _opdsUrl,
                decoration: const InputDecoration(labelText: 'Server address'),
                keyboardType: TextInputType.url,
                autocorrect: false,
              ),
              const SizedBox(height: 12),
              Row(
                children: [
                  Expanded(
                    child: TextField(
                      controller: _opdsUser,
                      decoration: const InputDecoration(
                        labelText: 'User name (if needed)',
                      ),
                      autocorrect: false,
                    ),
                  ),
                  const SizedBox(width: 12),
                  Expanded(
                    child: TextField(
                      controller: _opdsPassword,
                      decoration: const InputDecoration(labelText: 'Password'),
                      obscureText: true,
                    ),
                  ),
                ],
              ),
              const SizedBox(height: 12),
              Align(
                alignment: Alignment.centerLeft,
                child: FilledButton(
                  onPressed: _syncing ? null : _saveServer,
                  child: Text(_syncing ? 'Syncing…' : 'Save and sync'),
                ),
              ),
            ]),
            section('Appearance', [
              ValueListenableBuilder(
                valueListenable: uiScale,
                builder: (context, percent, _) => setting(
                  const Column(
                    crossAxisAlignment: CrossAxisAlignment.start,
                    children: [
                      Text('UI scale'),
                      Text(
                        'Ctrl+=  Ctrl+-  Ctrl+0',
                        style: TextStyle(fontSize: 12, color: paletteDim),
                      ),
                    ],
                  ),
                  [
                    OutlinedButton(
                      onPressed: _pickUiScale,
                      child: Text('$percent%'),
                    ),
                  ],
                ),
              ),
              const SizedBox(height: 12),
              ValueListenableBuilder(
                valueListenable: squareCorners,
                builder: (context, square, _) =>
                    setting(const Text('Corners'), [
                      SegmentedButton<bool>(
                        showSelectedIcon: false,
                        segments: const [
                          ButtonSegment(value: false, label: Text('Rounded')),
                          ButtonSegment(value: true, label: Text('Square')),
                        ],
                        selected: {square},
                        onSelectionChanged: (s) {
                          squareCorners.value = s.first;
                          setSetting('square', s.first ? '1' : '0');
                        },
                      ),
                    ]),
              ),
              const SizedBox(height: 12),
              setting(const Text('Reading: theme, font, spacing and layout'), [
                OutlinedButton(
                  onPressed: () => showReaderSettings(context, flow: true),
                  child: const Text('Books'),
                ),
                OutlinedButton(
                  onPressed: () => showReaderSettings(context, flow: false),
                  child: const Text('PDF and comics'),
                ),
              ]),
            ]),
            if (!Platform.isIOS)
              section('Highlights', [
                Text(
                  _exportDir.isEmpty
                      ? 'Choose a folder to keep one Markdown note per book with its highlights, notes and bookmarks. The notes are rewritten whenever a highlight changes.'
                      : 'Highlights are written to $_exportDir.',
                  style: const TextStyle(color: paletteDim),
                ),
                const SizedBox(height: 12),
                Wrap(
                  spacing: 8,
                  children: [
                    OutlinedButton(
                      onPressed: _pickExport,
                      child: Text(
                        _exportDir.isEmpty ? 'Choose folder' : 'Change folder',
                      ),
                    ),
                    if (_exportDir.isNotEmpty)
                      OutlinedButton(
                        onPressed: _export,
                        child: const Text('Export now'),
                      ),
                    if (_exportDir.isNotEmpty)
                      TextButton(
                        onPressed: () async {
                          await setSetting('export_dir', '');
                          setState(() => _exportDir = '');
                        },
                        child: const Text('Stop exporting'),
                      ),
                  ],
                ),
              ]),
            section('About', [
              const Text('B-Reader 0.1.0. Feeds, books, PDFs and comics.'),
              const SizedBox(height: 4),
              const Text(
                'Press ? on any page for its keyboard shortcuts.',
                style: TextStyle(color: paletteDim),
              ),
              const SizedBox(height: 12),
              Align(
                alignment: Alignment.centerLeft,
                child: OutlinedButton(
                  onPressed: () => showLicensePage(
                    context: context,
                    applicationName: 'B-Reader',
                  ),
                  child: const Text('Licenses'),
                ),
              ),
            ]),
          ],
        ),
      ),
    );
  }
}
