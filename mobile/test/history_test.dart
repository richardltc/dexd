import 'package:dex_mobile/src/gateway_client.dart';
import 'package:dex_mobile/src/history.dart';
import 'package:flutter_test/flutter_test.dart';

GatewayTxHistoryItem tx(String id, int delta, {int confirmations = 3}) => GatewayTxHistoryItem(
      coin: 'DIVI',
      txid: id,
      height: 100,
      confirmations: confirmations,
      deltaUnits: BigInt.from(delta),
      timestamp: 1000,
    );

void main() {
  List<(String, int)> lines(List<GatewayTxHistoryItem> rows) =>
      [for (final t in rows) (t.txid, t.deltaUnits.toInt())];

  test('a send with change is one line of what left the wallet', () {
    final gateway = [tx('send', -10000000000), tx('send', 9499997740)];
    expect(lines(mergeHistory(gateway, {}, [])), [('send', -500002260)]);
  });

  test('a reading that started on a guess does not turn change into money received', () {
    final gateway = [tx('send', -100), tx('send', 95)];
    final own = {'DIVI': (rows: [tx('send', 95), tx('old', 7)], whole: false)};
    expect(lines(mergeHistory(gateway, own, [])), [('send', -5), ('old', 7)]);
  });

  test('a whole reading wins, and what is waiting only fills gaps', () {
    final own = {'DIVI': (rows: [tx('a', -5)], whole: true)};
    final waiting = [tx('a', -4, confirmations: 0), tx('b', 9, confirmations: 0)];
    expect(lines(mergeHistory([tx('a', -6)], own, waiting)), [('a', -5), ('b', 9)]);
  });
}
