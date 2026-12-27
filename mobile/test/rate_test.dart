import 'package:dex_mobile/src/models.dart';
import 'package:dex_mobile/src/rate.dart';
import 'package:flutter_test/flutter_test.dart';

BigInt coins(String s) => parseAmount(s)!;

MarketOrder offer(String give, String giveAmount, String get, String getAmount) => MarketOrder(
      orderId: '', pair: '', giveCoin: give, giveUnits: coins(giveAmount), getCoin: get, getUnits: coins(getAmount), expiresAt: 0);

void main() {
  test('nobody has offered: nothing is suggested', () {
    expect(suggestedRate([offer('BTC', '1', 'RDD', '5')], 'LTC', 'RDD'), isNull);
  });

  test('uses the lowest asked and the highest given, halfway when both exist', () {
    final asked = [offer('LTC', '1', 'RDD', '120'), offer('LTC', '2', 'RDD', '220')]; // 120 and 110 RDD per LTC
    final given = [offer('RDD', '90', 'LTC', '1'), offer('RDD', '50', 'LTC', '0.5')]; // 90 and 100 RDD per LTC
    expect(suggestedRate(asked, 'LTC', 'RDD')!.amountFor(coins('3')), coins('330'));
    expect(suggestedRate(given, 'LTC', 'RDD')!.amountFor(coins('3')), coins('300'));
    expect(suggestedRate([...asked, ...given], 'LTC', 'RDD')!.amountFor(coins('3')), coins('315'));
  });

  test('one odd offer cannot pull the suggestion below what someone already gives', () {
    final rate = suggestedRate([offer('LTC', '1', 'RDD', '3'), offer('RDD', '100', 'LTC', '1')], 'LTC', 'RDD')!;
    expect((rate.amountFor(coins('2')), rate.basis), (coins('200'), 'the best offer you could take now'));
  });

  test('suggestions are rounded to read easily', () {
    expect(tidyAmount(coins('1234.56789')), coins('1235'));
    expect(tidyAmount(coins('12.3456')), coins('12.35'));
    expect(tidyAmount(coins('0.00123456')), coins('0.001235'));
    expect(tidyAmount(BigInt.from(7)), BigInt.from(7));
  });

  test('a rate reads as one coin for at least one of the other', () {
    expect(rateWords(coins('1095'), coins('10'), 'DIVI', 'RDD'), '1 DIVI = 109.5 RDD');
    expect(rateWords(coins('10'), coins('1095'), 'RDD', 'DIVI'), '1 DIVI = 109.5 RDD');
    expect(rateWords(coins('0.0004079'), coins('10'), 'DIVI', 'LTC'), '1 LTC = 24515.8 DIVI');
    expect(rateWords(BigInt.zero, coins('1'), 'DIVI', 'LTC'), '');
  });

  test('a quote says its rate, and what it leaves unused', () {
    expect(quoteNote(coins('575'), coins('575'), coins('5'), coins('4.9996'), 'RDD', 'DIVI'), 'About 4.9996 DIVI arrives in your wallet, after the network fee. 1 DIVI = 115 RDD.');
    expect(quoteNote(coins('600'), coins('575'), coins('5'), coins('4.9996'), 'RDD', 'DIVI'), startsWith('Uses 575 of your 600 RDD. About 4.9996 DIVI arrives'));
  });

  test('what arrives is said, less the network fee', () {
    final fee = coins('0.0004');
    expect(arrivesNote(coins('100'), fee, 'DIVI', added: false), 'The network fee, about 0.0004 DIVI, comes out of this: about 99.9996 DIVI arrives in your wallet.');
    expect(arrivesNote(coins('100.0004'), fee, 'DIVI', added: true), 'About 100 DIVI arrives in your wallet, after the network fee of about 0.0004 DIVI.');
    expect(arrivesNote(fee, fee, 'DIVI', added: false), isNull, reason: 'nothing would be left');
    expect(arrivesNote(coins('100'), null, 'DIVI', added: false), isNull);
    expect(arrivesNote(null, fee, 'DIVI', added: false), isNull);
  });

  test('the swaps on offer: added up, with the best rate, the coin being sent first', () {
    final all = swapOptions([
      offer('RDD', '520', 'DIVI', '5'),
      offer('DIVI', '10', 'RDD', '1150'),
      offer('DIVI', '4', 'RDD', '440'),
      offer('DIVI', '0.5', 'LTC', '1'),
    ], 'RDD');
    expect([for (final o in all) '${o.send}-${o.get}'], ['RDD-DIVI', 'DIVI-RDD', 'LTC-DIVI']);
    expect(all.first.count, 2);
    expect(all.first.units, coins('14'));
    expect(all.first.rate, '1 DIVI = 110 RDD');
    expect(swapOptions(const [], 'RDD'), isEmpty);
  });
}
