import 'dart:io';

import 'package:dex_mobile/src/home.dart';
import 'package:dex_mobile/src/models.dart';
import 'package:dex_mobile/src/offers.dart';
import 'package:dex_mobile/src/swaps.dart';
import 'package:flutter/foundation.dart';
import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';

BigInt u(num n) => BigInt.from((n * 100000000).round());

Swap swap(String id, {bool finished = true, int progress = 100}) => Swap.fromJson({
      'swap_id': id,
      'state': finished ? 'completed' : 'waiting_for_b',
      'status': 'Waiting for their DIVI to be locked',
      'progress_percent': progress,
      'deadline': null,
      'finished': finished,
      'watchers': 2,
      'locks_first': true,
      'coin_a': 'RDD',
      'coin_b': 'DIVI',
      'amount_a_units': 57500000000,
      'amount_b_units': 500000000,
      'steps': <dynamic>[],
    });

// two people give DIVI for RDD, one gives RDD for DIVI
final offers = [
  MarketOrder(orderId: 'a', pair: 'DIVI-RDD', giveCoin: 'DIVI', giveUnits: u(10), getCoin: 'RDD', getUnits: u(1150), expiresAt: 0),
  MarketOrder(orderId: 'b', pair: 'DIVI-RDD', giveCoin: 'DIVI', giveUnits: u(5), getCoin: 'RDD', getUnits: u(550), expiresAt: 0),
  MarketOrder(orderId: 'c', pair: 'DIVI-RDD', giveCoin: 'RDD', giveUnits: u(2000), getCoin: 'DIVI', getUnits: u(20), expiresAt: 0),
];

void main() {
  final asked = <String>[];

  Future<void> show(
    WidgetTester tester, {
    List<Swap> swaps = const [],
    bool exists = true,
    bool locked = false,
    bool read = true,
    bool swapsRead = true,
    List<MarketOrder>? on,
    List<MyOffer> mine = const [],
    Set<String> busy = const {},
    double textScale = 1,
    double width = 1080,
    Brightness brightness = Brightness.light,
  }) async {
    asked.clear();
    tester.view.physicalSize = Size(width, 6000);
    tester.view.devicePixelRatio = 2.75;
    addTearDown(tester.view.reset);
    await tester.pumpWidget(MaterialApp(
      debugShowCheckedModeBanner: false,
      theme: ThemeData(
        brightness: brightness,
        colorScheme: ColorScheme.fromSeed(seedColor: const Color(0xFF1D4ED8), brightness: brightness, surface: brightness == Brightness.light ? Colors.white : const Color(0xFF181B21)),
        scaffoldBackgroundColor: brightness == Brightness.light ? const Color(0xFFF6F7F9) : const Color(0xFF101216),
      ),
      home: MediaQuery.withClampedTextScaling(
        minScaleFactor: textScale,
        maxScaleFactor: textScale,
        child: Scaffold(
          body: SafeArea(
            child: HomeTab(
              coins: const [('BTC', 'Bitcoin'), ('LTC', 'Litecoin'), ('RDD', 'ReddCoin'), ('DIVI', 'Divi')],
              walletExists: exists,
              locked: locked,
              backupConfirmed: true,
              balances: !read ? const {} : {'BTC': BigInt.zero, 'LTC': u(1.25), 'RDD': u(18250.5), 'DIVI': BigInt.zero},
              pending: const {},
              lastBalances: {'RDD': (u(18250.5), 0)},
              notes: const {},
              busy: busy,
              offers: on ?? offers,
              looking: false,
              peers: 5,
              problem: null,
              swaps: ValueNotifier(swaps),
              mine: mine,
              onCancel: (o) => asked.add('cancel ${o.id}'),
              network: const Text('details'),
              icon: (c, s) => Image.asset('assets/coins/${c.toLowerCase()}.png', width: s, height: s),
              asOf: (_) => 'as of 14:05',
              onSwap: (a, b) => asked.add('swap $a $b'),
              swapsRead: swapsRead,
              onSetRate: (c, {get}) => asked.add('rate $c${get == null ? '' : ' for $get'}'),
              onReceive: (c) => asked.add('receive $c'),
              onWallet: () => asked.add('wallet'),
            ),
          ),
        ),
      ),
    ));
    await tester.pumpAndSettle();
  }

  test('the greeting says what is running', () {
    expect(greeting(8, 0), 'Good morning. All quiet.');
    expect(greeting(20, 1), 'Good evening. One swap is running.');
    expect(greeting(3, 2), 'Hello. 2 swaps are running.');
  });

  testWidgets("offers read from the user's side and lead to the swap", (tester) async {
    await show(tester, swaps: [swap('1')]);
    // someone who gives DIVI for RDD is a chance to send RDD and get DIVI
    expect(find.text('Send RDD, get DIVI'), findsOneWidget);
    expect(find.text('Up to 15 DIVI, from 550 RDD'), findsOneWidget);
    await tester.tap(find.widgetWithText(FilledButton, 'Swap'));
    await tester.tap(find.text('Get DIVI')); // there is no DIVI in the wallet
    expect(asked, ['swap RDD DIVI', 'receive DIVI']);
    // what can be done with the coins there are comes first
    expect(tester.getTopLeft(find.text('Send RDD, get DIVI')).dy, lessThan(tester.getTopLeft(find.text('Send DIVI, get RDD')).dy));
  });

  testWidgets('someone who wants one coin sees how much there is, and only the swaps that get it', (tester) async {
    Finder chip(String label) => find.widgetWithText(ChoiceChip, label);
    bool picked(String label) => tester.widget<ChoiceChip>(chip(label)).selected;
    final (toDivi, toRdd) = (find.text('Send RDD, get DIVI'), find.text('Send DIVI, get RDD'));
    await show(tester, swaps: [swap('1')]);
    expect(picked('All'), isTrue);
    expect([for (final l in ['BTC none', 'LTC none', 'RDD 2000', 'DIVI 15']) chip(l).evaluate().length], [1, 1, 1, 1]);
    await tester.tap(chip('RDD 2000'));
    await tester.pumpAndSettle();
    expect((toRdd.evaluate().length, toDivi.evaluate().length), (1, 0));
    await tester.tap(chip('BTC none'));
    await tester.pumpAndSettle();
    expect(find.text('Nobody else is offering BTC right now.'), findsOneWidget);
    await tester.tap(find.text('Not the swap you want? Set my rate'));
    expect(asked, ['rate null for BTC']);
    // new offers come in: the choice stays, and the amount follows
    await show(tester, swaps: [swap('1')], on: [...offers, MarketOrder(orderId: 'd', pair: 'BTC-RDD', giveCoin: 'BTC', giveUnits: u(0.0123456), getCoin: 'RDD', getUnits: u(900), expiresAt: 0)]);
    expect(picked('BTC 0.012345'), isTrue, reason: 'cut short, never rounded up');
    expect(find.text('Send RDD, get BTC'), findsOneWidget);
    await tester.tap(chip('All'));
    await tester.pumpAndSettle();
    expect((toRdd.evaluate().length, toDivi.evaluate().length), (1, 1));
    await show(tester, on: []);
    expect(find.byType(ChoiceChip), findsNothing, reason: 'nothing to choose from');
  });

  testWidgets('a running swap is on top, and old ones are one tap away', (tester) async {
    await show(tester, swaps: [swap('run', finished: false, progress: 40), for (var i = 0; i < 5; i++) swap('$i')]);
    expect(tester.getTopLeft(find.text('Swap in progress')).dy, lessThan(tester.getTopLeft(find.text('Your coins')).dy));
    await tester.scrollUntilVisible(find.text('All 5 finished swaps'), 200);
    expect(find.descendant(of: find.byType(HomeTab), matching: find.byKey(const ValueKey('3'))), findsNothing, reason: 'three of the five');
    await tester.tap(find.text('All 5 finished swaps'));
    await tester.pumpAndSettle();
    expect(find.byType(SwapCard), findsNWidgets(5));
  });

  testWidgets('locked, and without a wallet', (tester) async {
    await show(tester, locked: true); // kept up to date all the same
    expect(find.text('1.25 LTC'), findsOneWidget);
    expect(find.textContaining('as of'), findsNothing);
    await show(tester, locked: true, read: false);
    expect(find.text('18250.5 RDD'), findsOneWidget);
    expect(find.text('as of 14:05'), findsOneWidget);
    await tester.tap(find.widgetWithText(FilledButton, 'Unlock'));
    expect(asked, ['wallet']);
    await show(tester, exists: false, on: []);
    expect(find.text('Create or restore a wallet'), findsOneWidget);
    await tester.scrollUntilVisible(find.text('Nobody else is offering a swap right now.'), 200);
    expect(find.widgetWithText(FilledButton, 'Swap'), findsNothing);
  });

  testWidgets('the first swap has its steps, which go once one is done', (tester) async {
    final title = find.text('How to make your first swap');
    await show(tester);
    expect(title, findsOneWidget);
    expect(find.byIcon(Icons.check_circle), findsOneWidget, reason: 'there are coins, and no swap yet');
    await show(tester, swaps: [swap('run', finished: false, progress: 40)]);
    expect(find.byIcon(Icons.check_circle), findsNWidgets(2));
    await show(tester, swaps: [swap('1')]);
    expect(title, findsNothing);
    await show(tester, swapsRead: false);
    expect(title, findsNothing, reason: 'nobody is called new before their swaps are read');
    await show(tester, exists: false, swapsRead: false);
    expect(title, findsOneWidget);
  });

  testWidgets('a coin nobody wants now can be offered at a rate of your own', (tester) async {
    await show(tester, swaps: [swap('1')]);
    await tester.tap(find.widgetWithText(TextButton, 'Set my rate')); // LTC: RDD can be swapped, and there is no BTC or DIVI
    await tester.tap(find.text('Not the swap you want? Set my rate'));
    expect(asked, ['rate LTC', 'rate null']);
  });

  testWidgets('a narrow phone fits', (tester) async => show(tester, width: 880)); // 320 points wide

  testWidgets('large text fits', (tester) async => show(tester, textScale: 1.6, swaps: [swap('run', finished: false, progress: 40)]));

  // pictures of it, with DEX_SHOTS set to a folder (add --update-goldens)
  final shots = Platform.environment['DEX_SHOTS'];
  testWidgets('pictures', skip: shots == null, (tester) async {
    await tester.runAsync(() async {
      final fonts = '${Platform.environment['FLUTTER_ROOT']}/bin/cache/artifacts/material_fonts';
      for (final (family, files) in [('Roboto', ['Roboto-Regular.ttf', 'Roboto-Medium.ttf', 'Roboto-Bold.ttf']), ('MaterialIcons', ['MaterialIcons-Regular.otf'])]) {
        final loader = FontLoader(family);
        for (final f in files) {
          loader.addFont(File('$fonts/$f').readAsBytes().then((b) => ByteData.sublistView(b)));
        }
        await loader.load();
      }
    });
    Future<void> picture(String name) async {
      await tester.runAsync(() async {
        for (final e in find.byType(Image).evaluate()) {
          await precacheImage((e.widget as Image).image, e);
        }
      });
      await tester.pumpAndSettle();
      await expectLater(find.byType(MaterialApp), matchesGoldenFile('$shots/$name.png'));
    }

    await show(tester, swaps: [swap('run', finished: false, progress: 40), swap('1'), swap('2')]);
    await picture('home');
    await tester.tap(find.widgetWithText(ChoiceChip, 'RDD 2000'));
    await picture('home-rdd');
    await tester.tap(find.widgetWithText(ChoiceChip, 'BTC none'));
    await picture('home-btc');
    await show(tester, locked: true, brightness: Brightness.dark);
    await picture('home-dark-locked');
    await show(tester, textScale: 1.6);
    await picture('home-large-text');
  });

  testWidgets('offers made here are listed from the side of who made them, and can be cancelled', (tester) async {
    // selling RDD's partner coin, and buying it: the same pair seen from both sides
    Map<String, dynamic> j(String side, bool live) =>
        {'order_id': side, 'pair': 'DIVI-RDD', 'side': side, 'base_amount_units': 1000000000, 'price': '110.00000000', 'live': live};
    final mine = [MyOffer.fromJson(j('sell', true)), MyOffer.fromJson(j('buy', false))];
    await show(tester, mine: mine);
    expect(find.text('Your offers'), findsOneWidget);
    expect(find.text('Send 10 DIVI, get 1100 RDD'), findsOneWidget);
    expect(find.text('Send 1100 RDD, get 10 DIVI'), findsOneWidget);
    expect(find.text('Other people can take it now'), findsOneWidget);
    expect(find.text('Hidden for now. It comes back by itself.'), findsOneWidget);
    await tester.ensureVisible(find.text('Cancel').last); // the test font is tall
    await tester.pumpAndSettle();
    await tester.tap(find.text('Cancel').last);
    expect(asked, ['cancel buy']);
    await show(tester, mine: mine, locked: true);
    expect(find.text('Hidden until you unlock your wallet'), findsOneWidget);
    // more promised than there is: said so, but not while the coin is still being read
    final short = [...mine, MyOffer.fromJson({...j('buy', true), 'order_id': 'big', 'base_amount_units': 16000000000})];
    const why = 'Hidden: your offers need 18700 RDD and you have 18250.5. Add RDD or cancel an offer.';
    await show(tester, mine: short);
    expect(find.text(why), findsOneWidget);
    await show(tester, mine: short, busy: {'RDD'});
    expect(find.text(why), findsNothing);
    expect(find.text('Hidden for now. It comes back by itself.'), findsOneWidget);
    await show(tester);
    expect(find.text('Your offers'), findsNothing);
  });

  testWidgets('an offer goes up only when confirmed, and a refusal is shown in its own words', (tester) async {
    final calls = <String>[];
    var refuse = true;
    bool? up;
    Future<dynamic> call(String method, Map<String, dynamic> params) async {
      calls.add('$method ${params['give']} ${params['get']} ${params['parts']}');
      if (method == 'offers.plan') return {'can_split': true, 'least_give': '1', 'least_get': '110'};
      if (refuse) throw const SwapError('swaps from a phone are kept small');
      return <String, dynamic>{};
    }

    await tester.pumpWidget(MaterialApp(
      home: Scaffold(
        body: Builder(
          builder: (c) => TextButton(onPressed: () async => up = await reviewOffer(c, give: '10 DIVI', get: '1100 RDD', parts: true, arrives: 'about 1099.9 RDD', call: call), child: const Text('go')),
        ),
      ),
    ));
    await tester.tap(find.text('go'));
    await tester.pumpAndSettle();
    expect(find.textContaining('as little as 1 DIVI for 110 RDD'), findsOneWidget);
    expect(find.text('about 1099.9 RDD'), findsOneWidget);
    expect(calls, ['offers.plan 10 DIVI 1100 RDD true'], reason: 'nothing goes up by looking');
    await tester.tap(find.text('Publish offer'));
    await tester.pumpAndSettle();
    expect(find.textContaining('kept small'), findsOneWidget);
    expect(up, isNull);
    refuse = false;
    await tester.tap(find.text('Publish offer'));
    await tester.pumpAndSettle();
    expect(up, isTrue);
  });
}
