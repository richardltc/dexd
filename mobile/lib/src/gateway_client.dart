import 'dart:convert';
import 'dart:io';

import 'package:crypto/crypto.dart';

/// Summary returned by `dex-gateway`'s `gateway.info` RPC method.
class GatewayInfo {
  const GatewayInfo({
    required this.version,
    required this.network,
    required this.coins,
    required this.watchJobs,
    required this.mobileClients,
    required this.relayMaxCborBytes,
  });

  final String version;
  final String network;
  final List<String> coins;
  final int watchJobs;
  final int mobileClients;
  final int relayMaxCborBytes;

  factory GatewayInfo.fromJson(Map<String, dynamic> json) {
    final rawCoins = json['coins'] as List<dynamic>? ?? const [];
    return GatewayInfo(
      version: json['version'] as String? ?? 'unknown',
      network: json['network'] as String? ?? 'unknown',
      coins: rawCoins.map((e) => e.toString()).toList(growable: false),
      watchJobs: (json['watch_jobs'] as num?)?.toInt() ?? 0,
      mobileClients: (json['mobile_clients'] as num?)?.toInt() ?? 0,
      relayMaxCborBytes: (json['relay_max_cbor_bytes'] as num?)?.toInt() ?? 0,
    );
  }
}

/// Best indexed block tip returned by `chain.tip`.
class ChainTip {
  const ChainTip({
    required this.height,
    required this.hash,
    required this.merkleRoot,
    required this.time,
  });

  final int height;
  final String hash;
  final String merkleRoot;
  final int time;

  factory ChainTip.fromJson(Map<String, dynamic> json) {
    return ChainTip(
      height: (json['height'] as num?)?.toInt() ?? 0,
      hash: json['hash'] as String? ?? '',
      merkleRoot: json['merkle_root'] as String? ?? '',
      time: (json['time'] as num?)?.toInt() ?? 0,
    );
  }
}

/// Unspent output returned by `chain.utxos` (amounts always stay integer `BigInt` units).
class GatewayUtxo {
  const GatewayUtxo({
    required this.txid,
    required this.vout,
    required this.valueUnits,
    required this.scriptPubkeyHex,
    required this.height,
    required this.confirmations,
    required this.coinbase,
    this.prevTxRaw = '',
    this.txIndex = 0,
    this.merkleBranch = const [],
  });

  final String txid;
  final int vout;
  final BigInt valueUnits;
  final String scriptPubkeyHex;
  final int height;
  final int confirmations;
  final bool coinbase;

  /// The transaction that created this output; the Rust core reads the value from it.
  final String prevTxRaw;

  /// Where the gateway says that transaction is in its block, to be checked on the phone.
  final int txIndex;
  final List<String> merkleBranch;

  /// The same coin with the value and confirmations the phone worked out for itself.
  GatewayUtxo checked(BigInt value, int confirmationsSeen) => GatewayUtxo(
    txid: txid,
    vout: vout,
    valueUnits: value,
    scriptPubkeyHex: scriptPubkeyHex,
    height: height,
    confirmations: confirmationsSeen,
    coinbase: coinbase,
    prevTxRaw: prevTxRaw,
    txIndex: txIndex,
    merkleBranch: merkleBranch,
  );

  /// What the Rust core needs to check this coin.
  Map<String, dynamic> toCheck() => {
    'txid': txid,
    'vout': vout,
    'tx_raw': prevTxRaw,
    'height': height,
    'tx_index': txIndex,
    'merkle_branch': merkleBranch,
  };

  factory GatewayUtxo.fromJson(Map<String, dynamic> json) {
    final rawVal = json['value'];
    final units = rawVal is int
        ? BigInt.from(rawVal)
        : BigInt.tryParse(rawVal?.toString() ?? '0') ?? BigInt.zero;
    return GatewayUtxo(
      txid: json['txid'] as String? ?? '',
      vout: (json['vout'] as num?)?.toInt() ?? 0,
      valueUnits: units,
      scriptPubkeyHex: json['script_pubkey'] as String? ?? '',
      height: (json['height'] as num?)?.toInt() ?? 0,
      confirmations: (json['confirmations'] as num?)?.toInt() ?? 0,
      coinbase: json['coinbase'] as bool? ?? false,
      prevTxRaw: (json['proof'] as Map<String, dynamic>?)?['tx_raw'] as String? ?? '',
      txIndex: ((json['proof'] as Map<String, dynamic>?)?['tx_index'] as num?)?.toInt() ?? 0,
      merkleBranch: [
        for (final h in ((json['proof'] as Map<String, dynamic>?)?['merkle_branch'] as List<dynamic>? ?? const []))
          h.toString(),
      ],
    );
  }
}

/// Confirmed transaction history entry returned by `chain.history`.
class GatewayTxHistoryItem {
  const GatewayTxHistoryItem({
    required this.coin,
    required this.txid,
    required this.height,
    required this.confirmations,
    required this.deltaUnits,
    required this.timestamp,
  });

  final String coin;
  final String txid;
  final int height;
  final int confirmations;
  final BigInt deltaUnits;
  final int timestamp;

  factory GatewayTxHistoryItem.fromJson(String coin, Map<String, dynamic> json) {
    return GatewayTxHistoryItem(
      coin: coin,
      txid: json['txid'] as String? ?? '',
      height: (json['height'] as num?)?.toInt() ?? 0,
      confirmations: (json['confirmations'] as num?)?.toInt() ?? 0,
      deltaUnits: BigInt.tryParse(json['delta_units']?.toString() ?? '0') ?? BigInt.zero,
      timestamp: (json['timestamp'] as num?)?.toInt() ?? 0,
    );
  }
}

/// Live signed offer returned by `market.book` in integer `give → get` units.
class MarketOrder {
  const MarketOrder({
    required this.orderId,
    required this.pair,
    required this.giveCoin,
    required this.giveUnits,
    required this.getCoin,
    required this.getUnits,
    required this.expiresAt,
  });

  final String orderId;
  final String pair;
  final String giveCoin;
  final BigInt giveUnits;
  final String getCoin;
  final BigInt getUnits;
  final int expiresAt;

  factory MarketOrder.fromJson(Map<String, dynamic> json) {
    return MarketOrder(
      orderId: json['order_id'] as String? ?? '',
      pair: json['pair'] as String? ?? '',
      giveCoin: json['give_coin'] as String? ?? '',
      giveUnits: BigInt.tryParse(json['give_units']?.toString() ?? '0') ?? BigInt.zero,
      getCoin: json['get_coin'] as String? ?? '',
      getUnits: BigInt.tryParse(json['get_units']?.toString() ?? '0') ?? BigInt.zero,
      expiresAt: (json['expires_at'] as num?)?.toInt() ?? 0,
    );
  }
}

/// Formats integer smallest-unit amounts as a plain decimal string (never uses `double`).
String formatUnits(BigInt units, {int decimals = 8}) {
  final isNeg = units.isNegative;
  final abs = units.abs();
  final divisor = BigInt.from(10).pow(decimals);
  final whole = abs ~/ divisor;
  final frac = abs % divisor;
  if (frac == BigInt.zero) {
    return '${isNeg ? '-' : ''}$whole';
  }
  final fracStr = frac.toString().padLeft(decimals, '0').replaceAll(RegExp(r'0+$'), '');
  return '${isNeg ? '-' : ''}$whole.$fracStr';
}

/// Whether the app may talk to a gateway at `uri`: only over HTTPS, except to this device itself.
/// Without it anyone on the network could answer as the gateway.
bool gatewayUrlAllowed(Uri uri) {
  if (uri.scheme == 'https') return uri.host.isNotEmpty;
  return uri.scheme == 'http' && const ['127.0.0.1', 'localhost', '::1'].contains(uri.host);
}

/// The fingerprint as 64 lower-case hex digits, however it was pasted (colons, spaces), or null.
String? normalizePin(String pin) {
  final hex = pin.replaceAll(RegExp(r'[\s:]'), '').toLowerCase();
  return RegExp(r'^[0-9a-f]{64}$').hasMatch(hex) ? hex : null;
}

const pinRule = 'The certificate fingerprint must be 64 hex digits, as the gateway prints it.';
const pinMismatch =
    'The gateway showed a different certificate from the one you pinned. Do not use it unless you replaced the certificate yourself.';

const gatewayUrlRule = 'The gateway address must start with https://';

/// Lightweight JSON-RPC 2.0 client for talking to a `dex-gateway` instance.
class GatewayClient {
  /// With a `pin`, only the certificate with that SHA-256 fingerprint is accepted, whoever signed
  /// it: that is how a gateway reached by IP address, with its own certificate, is trusted.
  GatewayClient({required this.endpoint, String pin = '', HttpClient? httpClient})
    : _http = httpClient ?? _client(pin);

  static HttpClient _client(String pin) {
    final client = HttpClient()..connectionTimeout = const Duration(seconds: 15);
    if (pin.trim().isEmpty) return client;
    final wanted = normalizePin(pin);
    client.connectionFactory = (uri, proxyHost, proxyPort) async {
      if (wanted == null) throw StateError(pinRule);
      // no authority is trusted here: the pin alone decides
      final connecting = await SecureSocket.startConnect(
        uri.host,
        uri.port,
        context: SecurityContext(withTrustedRoots: false),
        onBadCertificate: (_) => true,
      );
      return ConnectionTask.fromSocket(
        connecting.socket.then((socket) {
          // Checked on the server's own certificate, after the handshake proved it holds the key,
          // and before a single byte of a request is sent.
          final cert = socket.peerCertificate;
          if (cert == null || sha256.convert(cert.der).toString() != wanted) {
            socket.destroy();
            throw const HandshakeException(pinMismatch);
          }
          return socket;
        }),
        connecting.cancel,
      );
    };
    return client;
  }

  final Uri endpoint;
  final HttpClient _http;

  Future<dynamic> _call(
    String method, [
    Map<String, dynamic> params = const {},
  ]) async {
    if (!gatewayUrlAllowed(endpoint)) throw StateError(gatewayUrlRule);
    final request = await _http.postUrl(endpoint);
    // a redirect could send the request on over plain HTTP
    request.followRedirects = false;
    request.headers.contentType = ContentType.json;
    request.write(
      jsonEncode({
        'jsonrpc': '2.0',
        'id': 1,
        'method': method,
        'params': params,
      }),
    );
    final response = await request.close();
    final body = await response.transform(utf8.decoder).join();
    final decoded = jsonDecode(body) as Map<String, dynamic>;
    final error = decoded['error'];
    if (error != null) {
      throw StateError('Gateway RPC error: $error');
    }
    return decoded['result'];
  }

  Future<GatewayInfo> info() async {
    final result = await _call('gateway.info') as Map<String, dynamic>? ?? const {};
    return GatewayInfo.fromJson(result);
  }

  Future<ChainTip?> chainTip(String coin) async {
    final result = await _call('chain.tip', {'coin': coin});
    if (result == null) return null;
    return ChainTip.fromJson(result as Map<String, dynamic>);
  }

  Future<int> watchStatus() async {
    final result = await _call('watch.status') as Map<String, dynamic>? ?? const {};
    return (result['jobs'] as num?)?.toInt() ?? 0;
  }

  Future<List<GatewayUtxo>> chainUtxos(String coin, List<String> scriptsHex) async {
    final result = await _call('chain.utxos', {
      'coin': coin,
      'scripts': scriptsHex,
    }) as Map<String, dynamic>? ?? const {};
    final list = result['utxos'] as List<dynamic>? ?? const [];
    return list
        .map((e) => GatewayUtxo.fromJson(e as Map<String, dynamic>))
        .toList(growable: false);
  }

  Future<String> chainBroadcast(String coin, String txRawHex) async {
    final result = await _call('chain.broadcast', {
      'coin': coin,
      'tx_raw': txRawHex,
    }) as Map<String, dynamic>? ?? const {};
    final accepted = result['accepted'] as bool? ?? false;
    final txid = result['txid'] as String? ?? '';
    if (!accepted || txid.isEmpty) {
      throw StateError('Gateway rejected the transaction.');
    }
    return txid;
  }

  Future<List<GatewayTxHistoryItem>> chainHistory(
    String coin,
    List<String> scriptsHex, {
    int limit = 50,
  }) async {
    final result = await _call('chain.history', {
      'coin': coin,
      'scripts': scriptsHex,
      'limit': limit,
    }) as Map<String, dynamic>? ?? const {};
    final list = result['history'] as List<dynamic>? ?? const [];
    return list
        .map((e) => GatewayTxHistoryItem.fromJson(coin, e as Map<String, dynamic>))
        .toList(growable: false);
  }

  Future<bool> registerPushWebhook({
    required String identity,
    required String webhookUrl,
  }) async {
    final result = await _call('push.register', {
      'identity': identity,
      'webhook_url': webhookUrl,
    }) as Map<String, dynamic>? ?? const {};
    return result['registered'] as bool? ?? false;
  }

  Future<List<String>> marketPairs() async {
    final result = await _call('market.pairs') as Map<String, dynamic>? ?? const {};
    final list = result['pairs'] as List<dynamic>? ?? const [];
    return list
        .map((e) => (e as Map<String, dynamic>)['pair']?.toString() ?? '')
        .where((p) => p.isNotEmpty)
        .toList(growable: false);
  }

  Future<List<MarketOrder>> marketBook(String pair, {int limit = 20}) async {
    final result = await _call('market.book', {
      'pair': pair,
      'limit': limit,
    }) as Map<String, dynamic>? ?? const {};
    final list = result['orders'] as List<dynamic>? ?? const [];
    return list
        .map((e) => MarketOrder.fromJson(e as Map<String, dynamic>))
        .toList(growable: false);
  }

  void close() => _http.close();
}
