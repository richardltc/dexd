import 'dart:convert';
import 'dart:io';

import 'package:dex_mobile/src/gateway_client.dart';
import 'package:flutter_test/flutter_test.dart';

void main() {
  test('GatewayClient parses info, chainTip, and watchStatus from JSON-RPC', () async {
    final server = await HttpServer.bind(InternetAddress.loopbackIPv4, 0);
    addTearDown(() => server.close(force: true));

    server.listen((req) async {
      final body = await utf8.decoder.bind(req).join();
      final decoded = jsonDecode(body) as Map<String, dynamic>;
      final method = decoded['method'] as String?;

      Object? result;
      switch (method) {
        case 'gateway.info':
          result = {
            'version': '0.1.28',
            'network': 'regtest',
            'coins': ['BTC', 'LTC', 'RDD', 'DIVI'],
            'watch_jobs': 2,
            'relay_max_cbor_bytes': 65536,
          };
        case 'chain.tip':
          final coin = (decoded['params'] as Map<String, dynamic>)['coin'];
          result = coin == 'LTC'
              ? {
                  'height': 123,
                  'hash': 'aa' * 32,
                  'merkle_root': 'bb' * 32,
                  'time': 1700000000,
                }
              : null;
        case 'watch.status':
          result = {'jobs': 2};
        case 'chain.utxos':
          result = {
            'utxos': [
              {
                'txid': 'cc' * 32,
                'vout': 1,
                'value': 150000000,
                'script_pubkey': '51',
                'height': 123,
                'confirmations': 2,
                'coinbase': false,
              }
            ]
          };
        case 'push.register':
          result = {'registered': true, 'count': 1};
        case 'market.pairs':
          result = {
            'pairs': [
              {'pair': 'LTC-RDD', 'count': 1}
            ]
          };
        case 'market.book':
          result = {
            'pair': 'LTC-RDD',
            'orders': [
              {
                'order_id': 'dd' * 32,
                'pair': 'LTC-RDD',
                'give_coin': 'LTC',
                'give_units': '150000000',
                'get_coin': 'RDD',
                'get_units': '30000000000',
                'expires_at': 1700000600,
              }
            ]
          };
        default:
          req.response.statusCode = 400;
          req.response.write(jsonEncode({'jsonrpc': '2.0', 'id': 1, 'error': {'code': -32601}}));
          await req.response.close();
          return;
      }

      req.response.headers.contentType = ContentType.json;
      req.response.write(jsonEncode({'jsonrpc': '2.0', 'id': 1, 'result': result}));
      await req.response.close();
    });

    final client = GatewayClient(endpoint: Uri.parse('http://127.0.0.1:${server.port}'));
    addTearDown(client.close);

    final info = await client.info();
    expect(info.version, '0.1.28');
    expect(info.network, 'regtest');
    expect(info.coins, ['BTC', 'LTC', 'RDD', 'DIVI']);
    expect(info.watchJobs, 2);

    final ltcTip = await client.chainTip('LTC');
    expect(ltcTip, isNotNull);
    expect(ltcTip!.height, 123);

    expect(await client.chainTip('BTC'), isNull);
    expect(await client.watchStatus(), 2);

    final utxos = await client.chainUtxos('LTC', ['51']);
    expect(utxos.length, 1);
    expect(utxos.first.valueUnits, BigInt.from(150000000));
    expect(formatUnits(utxos.first.valueUnits), '1.5');
    expect(formatUnits(BigInt.from(200000000)), '2');

    expect(
      await client.registerPushWebhook(
        identity: 'phone-1',
        webhookUrl: 'https://ntfy.example.com/opaque',
      ),
      isTrue,
    );

    final pairs = await client.marketPairs();
    expect(pairs, ['LTC-RDD']);
    final book = await client.marketBook('LTC-RDD');
    expect(book.length, 1);
    expect(formatUnits(book.first.giveUnits), '1.5');
    expect(book.first.giveCoin, 'LTC');
    expect(formatUnits(book.first.getUnits), '300');
    expect(book.first.getCoin, 'RDD');
  });

  test('only HTTPS gateways, or this device itself, are allowed', () {
    for (final ok in ['https://gateway.example.com', 'http://127.0.0.1:7660', 'http://localhost:7660']) {
      expect(gatewayUrlAllowed(Uri.parse(ok)), isTrue, reason: ok);
    }
    for (final no in ['http://192.168.1.5:7660', 'http://gateway.example.com', 'http://127.0.0.1.evil.com', 'ftp://127.0.0.1']) {
      expect(gatewayUrlAllowed(Uri.parse(no)), isFalse, reason: no);
    }
  });

}
