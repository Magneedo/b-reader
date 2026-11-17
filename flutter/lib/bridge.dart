import 'dart:async';
import 'dart:convert';
import 'dart:ffi';
import 'dart:io' show Platform;
import 'dart:typed_data';

import 'package:ffi/ffi.dart';

typedef _Reply = Void Function(Uint64 task, Pointer<Uint8> ptr, Size len);

final _lib = Platform.isIOS
    ? DynamicLibrary.process()
    : DynamicLibrary.open('libbreader_core.so');
final _call = _lib
    .lookupFunction<
      Void Function(
        Uint64,
        Pointer<NativeFunction<_Reply>>,
        Pointer<Uint8>,
        Size,
      ),
      void Function(int, Pointer<NativeFunction<_Reply>>, Pointer<Uint8>, int)
    >('br_call');
final _free = _lib
    .lookupFunction<
      Void Function(Pointer<Uint8>, Size),
      void Function(Pointer<Uint8>, int)
    >('br_free');
final _pending = <int, Completer<Object?>>{};
final _onReply = NativeCallable<_Reply>.listener(_reply);
int _nextTask = 0;

/// The buffer's last byte says what the rest is: 0 JSON, 1 error text, 2 bytes.
void _reply(int task, Pointer<Uint8> ptr, int len) {
  final waiting = _pending.remove(task);
  try {
    final body = ptr.asTypedList(len - 1);
    switch (ptr[len - 1]) {
      case 0:
        waiting?.complete(jsonDecode(utf8.decode(body)));
      case 2:
        waiting?.complete(Uint8List.fromList(body));
      default:
        waiting?.completeError(CoreError(utf8.decode(body)));
    }
  } catch (e, stack) {
    if (waiting != null && !waiting.isCompleted) {
      waiting.completeError(e, stack);
    }
  } finally {
    _free(ptr, len);
  }
}

/// An error reported by the Rust core, worded for the user.
class CoreError implements Exception {
  final String message;
  CoreError(this.message);
  @override
  String toString() => message;
}

/// Calls the Rust core. Answers with decoded JSON, or a [Uint8List] for the
/// methods that return bytes (pictures, pages).
Future<dynamic> core(String method, [Map<String, Object?> args = const {}]) {
  final request = utf8.encode(jsonEncode({'m': method, 'a': args}));
  final buffer = malloc<Uint8>(request.length);
  buffer.asTypedList(request.length).setAll(0, request);
  final task = _nextTask++;
  final waiting = Completer<Object?>();
  _pending[task] = waiting;
  // The core copies the request before returning.
  _call(task, _onReply.nativeFunction, buffer, request.length);
  malloc.free(buffer);
  return waiting.future;
}

Future<String?> getSetting(String key) async =>
    await core('setting_get', {'key': key}) as String?;

Future<void> setSetting(String key, String value) =>
    core('setting_set', {'key': key, 'value': value});
