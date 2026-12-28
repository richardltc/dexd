import 'package:dex_mobile/src/models.dart';
import 'package:dex_mobile/src/wallet.dart';
import 'package:flutter/material.dart';
import 'package:flutter_test/flutter_test.dart';

Map<String, dynamic> state({int? reading, bool scanning = false, bool complete = true, int offers = 0, int swaps = 0, int locked = 0}) => {
      'unlocked': true,
      'coins': [
        {'coin': 'LTC', 'state': 'synced', 'height': 500, 'time': 1700000000, 'reading_percent': reading, 'peers_disagree': false, 'offerable_units': 149990000},
        {'coin': 'BTC', 'state': 'connecting', 'height': 0, 'time': 0, 'reading_percent': null, 'peers_disagree': false},
      ],
      'balances': [
        {'coin': 'LTC', 'confirmed_units': 150000000, 'unconfirmed_units': 2, 'immature_units': 0,
         'available_units': 150000000 - offers - swaps, 'in_offers_units': offers, 'for_swaps_units': swaps, 'locked_in_swaps_units': locked, 'scanning': scanning, 'history_complete': complete},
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

  testWidgets('what offers and swaps have a claim on is shown under the balance, and nothing while all of it is free', (tester) async {
    List<(String, String)> lines(Map<String, dynamic> s) => [for (final (l, u) in WalletView.fromState(s).claims['LTC']!.lines) (l, formatUnits(u))];
    expect(lines(state()), isEmpty);
    expect(lines(state(offers: 100000000, swaps: 10000000, locked: 5)), [('Available', '0.4'), ('In your offers', '1'), ('Set aside for a swap', '0.1'), ('Locked in a swap, not counted above', '0.00000005')]);
    expect(lines(state(locked: 100000000)), [('Locked in a swap, not counted above', '1')]);
    tester.view.physicalSize = const Size(320, 600);
    tester.view.devicePixelRatio = 1;
    addTearDown(tester.view.reset);
    await tester.pumpWidget(MaterialApp(home: Material(child: ClaimLines(coin: 'LTC', claims: WalletView.fromState(state(offers: 150000000, locked: 123456789)).claims['LTC']!))));
    expect(find.text('0 LTC'), findsOneWidget);
    expect(tester.takeException(), isNull, reason: 'fits a small phone');
  });

  testWidgets('a payment says what it would pause', (tester) async {
    final p = Payment.fromJson({'txid': 'x', 'amount_units': 1, 'fee_units': 1, 'change_units': 0, 'broadcast_peers': 0, 'warnings': ['2 of your offers need these coins.']});
    await tester.pumpWidget(MaterialApp(home: Material(child: Column(children: [for (final w in p.warnings) SendWarning(w)]))));
    expect(find.text('2 of your offers need these coins.'), findsOneWidget);
    final c = WalletView.fromState(state(offers: 100000000)).claims['LTC']!;
    expect(c.sendHelp('LTC'), 'Available: 0.5 LTC, and 1 in your offers or a swap');
    expect(WalletView.fromState(state()).claims['LTC']!.sendHelp('LTC'), 'Available: 1.5 LTC');
  });

  test('a payment seen coming in is listed once', () {
    final v = WalletView.fromState(state());
    WalletTx seen(String id) => WalletTx(coin: 'LTC', txid: id, height: 0, confirmations: 0, deltaUnits: BigInt.one, timestamp: 300);
    expect([for (final t in withIncoming(v.history, [seen('new'), seen('arriving')])) t.txid], ['arriving', 'waiting', 'new', 'old']);
  });
}
