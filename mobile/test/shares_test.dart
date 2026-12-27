import 'package:dex_mobile/src/shares.dart';
import 'package:flutter/material.dart';
import 'package:flutter_test/flutter_test.dart';

void main() {
  test('a share is never more than there is, and 100% only for all of it', () {
    final max = BigInt.from(1000000007);
    expect(shareOf(max, 100), max);
    expect(shareOf(max, 25), BigInt.from(250000001));
    for (var p = 0; p <= 100; p++) {
      expect(percentOf(shareOf(max, p), max), p);
    }
    expect(percentOf(max - BigInt.one, max), 99);
    expect(percentOf(BigInt.one, max), 0);
    // so little that each percent is not a whole unit
    expect((shareOf(BigInt.from(3), 25), shareOf(BigInt.from(3), 100)), (BigInt.zero, BigInt.from(3)));
  });

  Future<void> show(WidgetTester tester, TextEditingController amount, BigInt? max) => tester.pumpWidget(
        MaterialApp(home: Scaffold(body: SharePicker(coin: 'LTC', max: max, amount: amount))),
      );
  Slider slider(WidgetTester tester) => tester.widget<Slider>(find.byType(Slider));

  testWidgets('the buttons and the slider fill in the amount, and follow what is typed', (tester) async {
    final amount = TextEditingController();
    await show(tester, amount, BigInt.from(800000000));
    expect(find.textContaining('100% is 8 LTC'), findsOneWidget);

    await tester.tap(find.text('25%'));
    await tester.pump();
    expect((amount.text, slider(tester).value), ('2', 25));
    expect(find.text('25% of the 8 LTC you can send.'), findsOneWidget);
    await tester.tap(find.text('100%'));
    await tester.pump();
    expect((amount.text, slider(tester).value), ('8', 100));

    // half way along
    await tester.tapAt(tester.getCenter(find.byType(Slider)));
    await tester.pumpAndSettle();
    expect((amount.text, slider(tester).value), ('4', 50));
    await tester.drag(find.byType(Slider), const Offset(-2000, 0));
    await tester.pumpAndSettle();
    expect((amount.text, slider(tester).value), ('', 0));

    amount.text = '6';
    await tester.pump();
    expect(slider(tester).value, 75);
    amount.text = '9';
    await tester.pump();
    expect(slider(tester).value, 100);
    expect(find.text('That is more than the 8 LTC that is free to send.'), findsOneWidget);
  });

  testWidgets('with nothing free, or no balance known yet, they cannot be used', (tester) async {
    final amount = TextEditingController();
    for (final max in [BigInt.zero, null]) {
      await show(tester, amount, max);
      expect(slider(tester).onChanged, isNull);
      await tester.tap(find.text('50%'));
      expect(amount.text, '');
      expect(find.textContaining('No LTC is free to send'), max == null ? findsNothing : findsOneWidget);
    }
  });
}
