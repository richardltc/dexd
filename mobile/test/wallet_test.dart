import 'package:dex_mobile/src/models.dart';
import 'package:dex_mobile/src/wallet.dart';
import 'package:flutter_test/flutter_test.dart';

Map<String, dynamic> state({int? reading, bool scanning = false, bool complete = true}) => {
      'unlocked': true,
      'coins': [
        {'coin': 'LTC', 'state': 'synced', 'height': 500, 'time': 1700000000, 'reading_percent': reading, 'peers_disagree': false, 'offerable_units': 149990000},
        {'coin': 'BTC', 'state': 'connecting', 'height': 0, 'time': 0, 'reading_percent': null, 'peers_disagree': false},
      ],
      'balances': [
        {'coin': 'LTC', 'confirmed_units': 150000000, 'unconfirmed_units': 2, 'immature_units': 0, 'scanning': scanning, 'history_complete': complete},
      ],
      'transactions': [
        {'coin': 'LTC', 'txid': 'old', 'height': 10, 'confirmations': 491, 'net': '2.5', 'time': 100},
        {'coin': 'LTC', 'txid': 'new', 'height': 20, 'confirmations': 481, 'net': '-0.00000001', 'time': 200},
        {'coin': 'LTC', 'txid': 'waiting', 'height': null, 'confirmations': 0, 'net': '-1', 'time': 0},
      ],
    };

void main() {
  test('balances, blocks and payments, with what is not in a block first', () {
    final v = WalletView.fromState(state());
    expect((v.balances['LTC'], v.returning['LTC']), (BigInt.from(150000000), BigInt.two));
    expect(v.free, {'LTC': BigInt.from(149990000)});
    expect((v.tips['LTC']!.height, v.tips.containsKey('BTC')), (500, false));
    expect(v.busy, {'BTC'});
    expect([for (final t in v.history) t.txid], ['waiting', 'new', 'old']);
    expect([for (final t in v.history) formatUnits(t.deltaUnits)], ['-1', '-0.00000001', '2.5']);
    expect(v.notes['LTC'], isEmpty);
  });

  test('a wallet still being read shows how far, and never half a balance', () {
    final v = WalletView.fromState(state(reading: 40, scanning: true));
    expect([...v.balances.keys, ...v.free.keys], isEmpty);
    expect(v.busy, contains('LTC'));
    expect(v.notes['LTC'], contains('40%'));
  });

  test('a balance that may leave out older coins says so', () {
    expect(WalletView.fromState(state(complete: false)).notes['LTC'], contains('Look for older coins'));
  });

  test('a payment seen coming in is listed once', () {
    final v = WalletView.fromState(state());
    WalletTx seen(String id) => WalletTx(coin: 'LTC', txid: id, height: 0, confirmations: 0, deltaUnits: BigInt.one, timestamp: 300);
    expect([for (final t in withIncoming(v.history, [seen('new'), seen('arriving')])) t.txid], ['arriving', 'waiting', 'new', 'old']);
  });
}
