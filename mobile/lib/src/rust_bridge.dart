import 'dart:convert';
import 'dart:ffi';
import 'dart:io';
import 'dart:isolate';

/// `mainnet`, unless the app was built for test coins (`--dart-define-from-file`, see `mobile/build.sh`).
const appNetwork = String.fromEnvironment('DEX_NETWORK', defaultValue: 'mainnet');

/// Only in a build for test coins: which nodes to use, as JSON.
const appTestNet = String.fromEnvironment('DEX_TEST_NET');

typedef _StringFnNative = Pointer<Uint8> Function();
typedef _StringFnDart = Pointer<Uint8> Function();
typedef _GenerateWordsNative = Pointer<Uint8> Function(Uint32);
typedef _GenerateWordsDart = Pointer<Uint8> Function(int);
typedef _ReceiveAddressNative =
    Pointer<Uint8> Function(
      Pointer<Uint8>,
      Pointer<Uint8>,
      Pointer<Uint8>,
      Uint32,
    );
typedef _ReceiveAddressDart =
    Pointer<Uint8> Function(
      Pointer<Uint8>,
      Pointer<Uint8>,
      Pointer<Uint8>,
      int,
    );
typedef _WalletExistsNative = Int32 Function(Pointer<Uint8>);
typedef _WalletExistsDart = int Function(Pointer<Uint8>);
typedef _WalletSaveNative =
    Int32 Function(Pointer<Uint8>, Pointer<Uint8>, Pointer<Uint8>);
typedef _WalletSaveDart =
    int Function(Pointer<Uint8>, Pointer<Uint8>, Pointer<Uint8>);
typedef _WalletUnlockNative =
    Pointer<Uint8> Function(Pointer<Uint8>, Pointer<Uint8>);
typedef _WalletUnlockDart =
    Pointer<Uint8> Function(Pointer<Uint8>, Pointer<Uint8>);
typedef _ValidateAddrNative =
    Int32 Function(Pointer<Uint8>, Pointer<Uint8>, Pointer<Uint8>);
typedef _ValidateAddrDart =
    int Function(Pointer<Uint8>, Pointer<Uint8>, Pointer<Uint8>);
typedef _AddressScriptNative =
    Pointer<Uint8> Function(Pointer<Uint8>, Pointer<Uint8>, Pointer<Uint8>);
typedef _AddressScriptDart =
    Pointer<Uint8> Function(Pointer<Uint8>, Pointer<Uint8>, Pointer<Uint8>);
typedef _BuildPaymentNative = Pointer<Uint8> Function(Pointer<Uint8>);
typedef _BuildPaymentDart = Pointer<Uint8> Function(Pointer<Uint8>);
typedef _ValidateTwoNative = Int32 Function(Pointer<Uint8>, Pointer<Uint8>);
typedef _ValidateTwoDart = int Function(Pointer<Uint8>, Pointer<Uint8>);
typedef _QrRowsNative = Pointer<Uint8> Function(Pointer<Uint8>);
typedef _QrRowsDart = Pointer<Uint8> Function(Pointer<Uint8>);
typedef _AllocNative = Pointer<Uint8> Function(IntPtr);
typedef _AllocDart = Pointer<Uint8> Function(int);
typedef _DeallocNative = Void Function(Pointer<Uint8>, IntPtr);
typedef _DeallocDart = void Function(Pointer<Uint8>, int);
typedef _FreeFnNative = Void Function(Pointer<Uint8>);
typedef _FreeFnDart = void Function(Pointer<Uint8>);

String _readAndFreeCString(Pointer<Uint8> ptr, _FreeFnDart free) {
  if (ptr == nullptr) return '';
  try {
    final bytes = <int>[];
    var i = 0;
    while (true) {
      final b = (ptr + i).value;
      if (b == 0) break;
      bytes.add(b);
      i++;
    }
    return utf8.decode(bytes);
  } finally {
    free(ptr);
  }
}

/// Result of building and signing a payment locally in `dex-mobile`.
class SignedPayment {
  const SignedPayment({
    required this.txid,
    required this.txRaw,
    required this.feeUnits,
    required this.amountUnits,
    required this.changeUnits,
    required this.vsize,
  });

  final String txid;
  final String txRaw;
  final BigInt feeUnits;
  final BigInt amountUnits;
  final BigInt changeUnits;
  final int vsize;
}

/// Thin `dart:ffi` binding to `libdex_mobile.so` (zero extra pub dependencies).
///
/// On platforms/tests where the native library isn't present, [tryOpen] returns `null`.
class DexRustCore {
  DexRustCore._(
    this._coreVersion,
    this._supportedCoinsJson,
    this._generateWords,
    this._receiveAddress,
    this._changeAddress,
    this._walletExists,
    this._walletSaveNew,
    this._walletUnlockWords,
    this._validateAddress,
    this._addressScriptHex,
    this._buildSignedPaymentJson,
    this._qrRowsJson,
    this._chainsInit,
    this._chainsStop,
    this._checkCoinsJson,
    this._ownCoinsJson,
    this._sendJson,
    this._sentJson,
    this._listenJson,
    this._peerOffersJson,
    this._swapsJson,
    this._useTestNet,
    this._walletScriptsJson,
    this._alloc,
    this._dealloc,
    this._free,
  );

  final _StringFnDart _coreVersion;
  final _StringFnDart _supportedCoinsJson;
  final _GenerateWordsDart _generateWords;
  final _ReceiveAddressDart _receiveAddress;
  final _ReceiveAddressDart _changeAddress;
  final _WalletExistsDart _walletExists;
  final _WalletSaveDart _walletSaveNew;
  final _WalletUnlockDart _walletUnlockWords;
  final _ValidateAddrDart _validateAddress;
  final _AddressScriptDart _addressScriptHex;
  final _BuildPaymentDart _buildSignedPaymentJson;
  final _QrRowsDart _qrRowsJson;
  final _ValidateTwoDart _chainsInit;
  final void Function() _chainsStop;
  final _QrRowsDart _checkCoinsJson;
  final _QrRowsDart _ownCoinsJson;
  final _QrRowsDart _sendJson;
  final _QrRowsDart _sentJson;
  final _QrRowsDart _listenJson;
  final _StringFnDart _peerOffersJson;
  final _QrRowsDart _swapsJson;
  final _WalletExistsDart _useTestNet;
  final _QrRowsDart _walletScriptsJson;
  final _AllocDart _alloc;
  final _DeallocDart _dealloc;
  final _FreeFnDart _free;

  static DexRustCore? tryOpen() {
    if (!Platform.isAndroid && !Platform.isLinux) return null;
    try {
      final lib = DynamicLibrary.open('libdex_mobile.so');
      return DexRustCore._(
        lib
            .lookup<NativeFunction<_StringFnNative>>('dex_core_version')
            .asFunction<_StringFnDart>(),
        lib
            .lookup<NativeFunction<_StringFnNative>>('dex_supported_coins_json')
            .asFunction<_StringFnDart>(),
        lib
            .lookup<NativeFunction<_GenerateWordsNative>>('dex_generate_words')
            .asFunction<_GenerateWordsDart>(),
        lib
            .lookup<NativeFunction<_ReceiveAddressNative>>(
              'dex_receive_address',
            )
            .asFunction<_ReceiveAddressDart>(),
        lib
            .lookup<NativeFunction<_ReceiveAddressNative>>('dex_change_address')
            .asFunction<_ReceiveAddressDart>(),
        lib
            .lookup<NativeFunction<_WalletExistsNative>>('dex_wallet_exists')
            .asFunction<_WalletExistsDart>(),
        lib
            .lookup<NativeFunction<_WalletSaveNative>>('dex_wallet_save_new')
            .asFunction<_WalletSaveDart>(),
        lib
            .lookup<NativeFunction<_WalletUnlockNative>>(
              'dex_wallet_unlock_words',
            )
            .asFunction<_WalletUnlockDart>(),
        lib
            .lookup<NativeFunction<_ValidateAddrNative>>('dex_validate_address')
            .asFunction<_ValidateAddrDart>(),
        lib
            .lookup<NativeFunction<_AddressScriptNative>>(
              'dex_address_script_hex',
            )
            .asFunction<_AddressScriptDart>(),
        lib
            .lookup<NativeFunction<_BuildPaymentNative>>(
              'dex_build_signed_payment_json',
            )
            .asFunction<_BuildPaymentDart>(),
        lib
            .lookup<NativeFunction<_QrRowsNative>>('dex_qr_rows_json')
            .asFunction<_QrRowsDart>(),
        lib
            .lookup<NativeFunction<_ValidateTwoNative>>('dex_chains_init')
            .asFunction<_ValidateTwoDart>(),
        lib
            .lookup<NativeFunction<Void Function()>>('dex_chains_stop')
            .asFunction<void Function()>(),
        lib
            .lookup<NativeFunction<_QrRowsNative>>('dex_check_coins_json')
            .asFunction<_QrRowsDart>(),
        lib
            .lookup<NativeFunction<_QrRowsNative>>('dex_own_coins_json')
            .asFunction<_QrRowsDart>(),
        lib
            .lookup<NativeFunction<_QrRowsNative>>('dex_send_json')
            .asFunction<_QrRowsDart>(),
        lib
            .lookup<NativeFunction<_QrRowsNative>>('dex_sent_json')
            .asFunction<_QrRowsDart>(),
        lib
            .lookup<NativeFunction<_QrRowsNative>>('dex_listen_json')
            .asFunction<_QrRowsDart>(),
        lib
            .lookup<NativeFunction<_StringFnNative>>('dex_peer_offers_json')
            .asFunction<_StringFnDart>(),
        lib
            .lookup<NativeFunction<_QrRowsNative>>('dex_swaps_json')
            .asFunction<_QrRowsDart>(),
        lib
            .lookup<NativeFunction<_WalletExistsNative>>('dex_use_test_net')
            .asFunction<_WalletExistsDart>(),
        lib
            .lookup<NativeFunction<_QrRowsNative>>('dex_wallet_scripts_json')
            .asFunction<_QrRowsDart>(),
        lib
            .lookup<NativeFunction<_AllocNative>>('dex_alloc')
            .asFunction<_AllocDart>(),
        lib
            .lookup<NativeFunction<_DeallocNative>>('dex_dealloc')
            .asFunction<_DeallocDart>(),
        lib
            .lookup<NativeFunction<_FreeFnNative>>('dex_string_free')
            .asFunction<_FreeFnDart>(),
      );
    } catch (_) {
      return null;
    }
  }

  T _withCString<T>(String value, T Function(Pointer<Uint8> ptr) fn) {
    final encoded = utf8.encode(value);
    final len = encoded.length + 1;
    final ptr = _alloc(len);
    for (var i = 0; i < encoded.length; i++) {
      (ptr + i).value = encoded[i];
    }
    (ptr + encoded.length).value = 0;
    try {
      return fn(ptr);
    } finally {
      _dealloc(ptr, len);
    }
  }

  String coreVersion() => _readAndFreeCString(_coreVersion(), _free);

  List<Map<String, dynamic>> supportedCoins() {
    final raw = _readAndFreeCString(_supportedCoinsJson(), _free);
    final decoded = jsonDecode(raw) as List<dynamic>;
    return decoded.cast<Map<String, dynamic>>();
  }

  String generateWords({int wordCount = 12}) =>
      _readAndFreeCString(_generateWords(wordCount), _free);

  String receiveAddress({
    required String words,
    required String coin,
    String network = appNetwork,
    int index = 0,
  }) {
    return _withCString(words, (wPtr) {
      return _withCString(coin, (cPtr) {
        return _withCString(network, (nPtr) {
          final ptr = _receiveAddress(wPtr, cPtr, nPtr, index);
          return _readAndFreeCString(ptr, _free);
        });
      });
    });
  }

  String changeAddress({
    required String words,
    required String coin,
    String network = appNetwork,
    int index = 0,
  }) {
    return _withCString(words, (wPtr) {
      return _withCString(coin, (cPtr) {
        return _withCString(network, (nPtr) {
          final ptr = _changeAddress(wPtr, cPtr, nPtr, index);
          return _readAndFreeCString(ptr, _free);
        });
      });
    });
  }

  bool walletExists(String path) =>
      _withCString(path, (pPtr) => _walletExists(pPtr) != 0);

  bool walletSaveNew({
    required String path,
    required String words,
    required String password,
  }) {
    return _withCString(path, (pPtr) {
      return _withCString(words, (wPtr) {
        return _withCString(password, (pwPtr) {
          return _walletSaveNew(pPtr, wPtr, pwPtr) != 0;
        });
      });
    });
  }

  String? walletUnlockWords({required String path, required String password}) {
    return _withCString(path, (pPtr) {
      return _withCString(password, (pwPtr) {
        final ptr = _walletUnlockWords(pPtr, pwPtr);
        if (ptr == nullptr) return null;
        return _readAndFreeCString(ptr, _free);
      });
    });
  }

  bool validateAddress({
    required String coin,
    required String address,
    String network = appNetwork,
  }) {
    return _withCString(coin, (cPtr) {
      return _withCString(network, (nPtr) {
        return _withCString(address, (aPtr) {
          return _validateAddress(cPtr, nPtr, aPtr) != 0;
        });
      });
    });
  }

  String? addressScriptHex({
    required String coin,
    required String address,
    String network = appNetwork,
  }) {
    return _withCString(coin, (cPtr) {
      return _withCString(network, (nPtr) {
        return _withCString(address, (aPtr) {
          final ptr = _addressScriptHex(cPtr, nPtr, aPtr);
          if (ptr == nullptr) return null;
          final hexStr = _readAndFreeCString(ptr, _free);
          return hexStr.isEmpty ? null : hexStr;
        });
      });
    });
  }

  /// Builds and signs a payment transaction locally. Returns `(payment, error)`.
  (SignedPayment?, String?) buildSignedPayment({
    required String words,
    required String coin,
    required String toAddress,
    required BigInt amountUnits,
    required List<Map<String, dynamic>> utxos,
    int maxReceiveIndex = 0,
    int maxChangeIndex = 0,
    String network = appNetwork,
  }) {
    final payload = jsonEncode({
      'words': words,
      'coin': coin,
      'network': network,
      'to_address': toAddress,
      'amount_units': amountUnits.toString(),
      'utxos': utxos,
      'max_receive_index': maxReceiveIndex,
      'max_change_index': maxChangeIndex,
    });
    return _withCString(payload, (reqPtr) {
      final ptr = _buildSignedPaymentJson(reqPtr);
      if (ptr == nullptr) return (null, 'Could not build transaction.');
      final raw = _readAndFreeCString(ptr, _free);
      final map = jsonDecode(raw) as Map<String, dynamic>;
      if (map['ok'] != true) {
        return (null, map['error']?.toString() ?? 'Could not build transaction.');
      }
      return (
        SignedPayment(
          txid: map['txid'] as String,
          txRaw: map['tx_raw'] as String,
          feeUnits: BigInt.parse(map['fee_units'].toString()),
          amountUnits: BigInt.parse(map['amount_units'].toString()),
          changeUnits: BigInt.parse(map['change_units'].toString()),
          vsize: (map['vsize'] as num).toInt(),
        ),
        null,
      );
    });
  }

  /// Says where the phone keeps the block headers it checks coins against.
  bool chainsInit(String dir, {String network = appNetwork}) {
    if (appTestNet.isNotEmpty) _withCString(appTestNet, _useTestNet);
    return _withCString(
      dir,
      (dPtr) => _withCString(network, (nPtr) => _chainsInit(dPtr, nPtr) != 0),
    );
  }

  void chainsStop() => _chainsStop();

  Map<String, dynamic>? _json(_QrRowsDart call, String request) {
    return _withCString(request, (reqPtr) {
      final ptr = call(reqPtr);
      if (ptr == nullptr) return null;
      return jsonDecode(_readAndFreeCString(ptr, _free)) as Map<String, dynamic>;
    });
  }

  Map<String, dynamic>? checkCoins(String request) => _json(_checkCoinsJson, request);

  Map<String, dynamic>? ownCoins(String request) => _json(_ownCoinsJson, request);

  /// Starts the phone's own peer connections if need be; offers heard so far.
  Map<String, dynamic>? peerOffers() {
    final ptr = _peerOffersJson();
    if (ptr == nullptr) return null;
    return jsonDecode(_readAndFreeCString(ptr, _free)) as Map<String, dynamic>;
  }

  Map<String, dynamic>? send(String request) => _json(_sendJson, request);

  Map<String, dynamic>? sent(String request) => _json(_sentJson, request);

  Map<String, dynamic>? listen(String request) => _json(_listenJson, request);

  /// Asks something of the swap engine. Can wait for the other side.
  Map<String, dynamic>? swaps(String request) => _json(_swapsJson, request);

  Map<String, dynamic>? walletScripts(String request) => _json(_walletScriptsJson, request);

  List<String> qrRows(String text) {
    return _withCString(text, (tPtr) {
      final ptr = _qrRowsJson(tPtr);
      if (ptr == nullptr) return const [];
      final raw = _readAndFreeCString(ptr, _free);
      final decoded = jsonDecode(raw) as List<dynamic>;
      return decoded.map((e) => e.toString()).toList(growable: false);
    });
  }
}

// Top-level, so that only the request string travels to the background isolate. The work is slow
// enough to drop frames if it ran on the UI thread.

Future<Map<String, dynamic>?> checkCoinsInBackground(String request) =>
    Isolate.run(() => DexRustCore.tryOpen()?.checkCoins(request));

/// The wallet's own coins as far as this phone has read the chain (JSON in, map out).
Future<Map<String, dynamic>?> ownCoinsInBackground(String request) =>
    Isolate.run(() => DexRustCore.tryOpen()?.ownCoins(request));
Future<Map<String, dynamic>?> peerOffersInBackground() =>
    Isolate.run(() => DexRustCore.tryOpen()?.peerOffers());

Future<Map<String, dynamic>?> sendInBackground(String request) =>
    Isolate.run(() => DexRustCore.tryOpen()?.send(request));

Future<Map<String, dynamic>?> sentInBackground(String request) =>
    Isolate.run(() => DexRustCore.tryOpen()?.sent(request));

Future<Map<String, dynamic>?> listenInBackground(String request) =>
    Isolate.run(() => DexRustCore.tryOpen()?.listen(request));

Future<Map<String, dynamic>?> swapsInBackground(String request) =>
    Isolate.run(() => DexRustCore.tryOpen()?.swaps(request));

Future<void> chainsStopInBackground() =>
    Isolate.run(() => DexRustCore.tryOpen()?.chainsStop());

Future<Map<String, dynamic>?> walletScriptsInBackground(String request) =>
    Isolate.run(() => DexRustCore.tryOpen()?.walletScripts(request));
