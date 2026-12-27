import 'package:dex_mobile/src/models.dart';
import 'package:dex_mobile/src/swaps.dart';
import 'package:flutter/material.dart';
import 'package:flutter_test/flutter_test.dart';

Map<String, dynamic> info(String state, {int? watchers, bool finished = false}) => {
      'swap_id': 'aa' * 32,
      'state': state,
      'status': 'from dexd',
      'progress_percent': 20,
      'deadline': 1800000000,
      'finished': finished,
      'watchers': watchers,
      'locks_first': true,
      'coin_a': 'LTC',
      'coin_b': 'BTC',
      'amount_a_units': 500000000,
      'amount_b_units': 10000000,
      'steps': [
        {'text': 'Terms agreed', 'state': 'done', 'confirmations': null, 'required': null},
        {'text': 'Locking your LTC', 'state': 'current', 'confirmations': 9, 'required': 6},
      ],
    };

final quote = {
  'quote_id': 'q',
  'give': '5 LTC',
  'get': '0.1 BTC',
  'receive': 'about 0.09992 BTC',
  'fees': [
    {'coin': 'LTC', 'text': 'about 0.000025 LTC'},
    {'coin': 'BTC', 'text': 'about 0.00008 BTC'},
  ],
  'warnings': [],
  'estimated_duration_secs': 5100,
  'expires_at': DateTime.now().millisecondsSinceEpoch ~/ 1000 + 600,
};

void main() {
  test('who sends what follows who locks first', () {
    final s = Swap.fromJson(info('funding_a'));
    expect((s.sendCoin, s.getCoin, formatUnits(s.sendUnits)), ('LTC', 'BTC', '5'));
    final other = Swap.fromJson({...info('proposed'), 'locks_first': false});
    expect((other.sendCoin, other.getCoin), ('BTC', 'LTC'));
  });

  test('the refund is only called safe once two dexds hold it', () {
    for (final (n, safe) in [(null, false), (0, false), (1, false), (2, true)]) {
      final s = Swap.fromJson(info('funding_a', watchers: n));
      expect(s.note!.startsWith('Two other dexds hold your refund'), safe, reason: '$n');
    }
    expect(Swap.fromJson(info('waiting_to_refund_a')).waitsForRefund, isTrue);
  });

  testWidgets('a swap that did not go through says when the coins come back, and cannot be cancelled', (tester) async {
    final swaps = ValueNotifier([Swap.fromJson(info('waiting_to_refund_a'))]);
    await tester.pumpWidget(MaterialApp(home: SwapScreen(id: 'aa' * 32, swaps: swaps, amount: formatUnits)));
    expect(find.textContaining('comes back by itself'), findsOneWidget);
    expect(find.textContaining('You can have it from'), findsOneWidget);
    expect(find.text('6 of 6'), findsOneWidget);
    expect(find.text('Cancel swap'), findsNothing);
    swaps.value = [Swap.fromJson(info('accepted'))];
    await tester.pump();
    expect(find.text('Cancel swap'), findsOneWidget);
  });

  testWidgets('a refusal is shown in full, starts nothing, and a new price can be asked for', (tester) async {
    var quotes = 0;
    Object? result = 'nothing yet';
    Future<dynamic> call(String method, Map<String, dynamic> params) async {
      if (method == 'swap.quote') {
        quotes++;
        expect(params, {'give': '5 LTC', 'get': 'BTC'});
        return quote;
      }
      expect((method, params['quote_id']), ('swap.start', 'q'));
      throw const SwapError('only 0 of the 2 dexds needed to watch this swap could be found', 'Try again in a minute.');
    }

    await tester.pumpWidget(MaterialApp(
      home: Builder(
        builder: (context) => Scaffold(
          body: TextButton(onPressed: () async => result = await reviewSwap(context, give: '5 LTC', get: 'BTC', call: call), child: const Text('go')),
        ),
      ),
    ));
    await tester.tap(find.text('go'));
    await tester.pumpAndSettle();
    expect(find.text('Arrives in your wallet'), findsOneWidget);
    expect(find.text('about 0.09992 BTC'), findsOneWidget);
    await tester.tap(find.textContaining('Start swap ('));
    await tester.pump(const Duration(milliseconds: 100));
    expect(find.textContaining('only 0 of the 2'), findsOneWidget);
    expect(find.textContaining('Try again in a minute.'), findsOneWidget);
    await tester.tap(find.text('Get a new price'));
    await tester.pump(const Duration(milliseconds: 100));
    expect(quotes, 2);
    await tester.tap(find.text('Not now'));
    await tester.pumpAndSettle();
    expect(result, isNull);
  });
}
