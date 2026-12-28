// A whole swap through the app's own screens, with the real Rust core and the playground's real test chains
// (docs/spec/09-phone-swaps.md, "Trying it"). Skipped unless DEX_LIVE is set; `mobile/live_test.sh` runs it.
import 'dart:convert';
import 'dart:io';

import 'package:dex_mobile/main.dart';
import 'package:dex_mobile/src/rust_bridge.dart';
import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';

const _password = 'a-test-password';

void main() {
  final env = Platform.environment;

  testWidgets('a swap from the first tap to the coins', (tester) async {
    tester.view.physicalSize = const Size(1080, 2200);
    tester.view.devicePixelRatio = 2.6;
    addTearDown(tester.view.reset);
    final app = Directory.systemTemp.createTempSync('dexd-live');
    addTearDown(() => app.deleteSync(recursive: true));
    // side by side, as Android has them
    final dir = Directory('${app.path}/files')..createSync();
    final noBackup = Directory('${app.path}/no_backup')..createSync();
    var serviceStarts = 0;
    tester.binding.defaultBinaryMessenger.setMockMethodCallHandler(const MethodChannel('io.dexd/app'), (call) async {
      if (call.method == 'swapServiceStart') serviceStarts++;
      return switch (call.method) {
        'getFilesDir' => dir.path,
        'getNoBackupDir' => noBackup.path,
        'swapServiceStart' => true,
        _ => false,
      };
    });
    await tester.runAsync(() async {
      final fonts = '${env['FLUTTER_ROOT']}/bin/cache/artifacts/material_fonts';
      for (final (family, files) in [('Roboto', ['Roboto-Regular.ttf', 'Roboto-Medium.ttf', 'Roboto-Bold.ttf']), ('MaterialIcons', ['MaterialIcons-Regular.otf'])]) {
        final loader = FontLoader(family);
        for (final f in files) {
          loader.addFont(File('$fonts/$f').readAsBytes().then((b) => ByteData.sublistView(b)));
        }
        await loader.load();
      }
    });
    final core = DexRustCore.tryOpen()!;
    final words = core.generateWords(); // a new wallet, as the playground may have been used before
    core.walletSaveNew(path: '${dir.path}/wallet.dexw', password: _password, words: words);
    File('${dir.path}/settings.json').writeAsStringSync(jsonEncode({'backup_confirmed': true}));

    // lets real time pass for the core, and the same time for the app's timers
    Future<void> live([int ms = 500]) async {
      await tester.runAsync(() => Future<void>.delayed(Duration(milliseconds: ms)));
      await tester.pump(Duration(milliseconds: ms));
    }

    Future<void> until(String what, bool Function() ready, {int secs = 90}) async {
      final t = Stopwatch()..start();
      while (!ready()) {
        if (t.elapsed.inSeconds > secs) {
          final texts = tester.widgetList<Text>(find.byType(Text)).map((t) => t.data).join(' | ');
          fail('waited $secs s for $what; on screen: $texts');
        }
        await live();
      }
    }

    var shot = 0;
    Future<void> picture(String name) async {
      await expectLater(find.byType(MaterialApp), matchesGoldenFile('${env['DEX_SHOTS']}/${(++shot).toString().padLeft(2, '0')}-$name.png'));
    }

    bool shows(String text) => find.textContaining(text).evaluate().isNotEmpty;

    await tester.pumpWidget(const DexMobileApp());
    await until('the wallet to be found', () => shows('Unlock'));
    await picture('locked');
    // typed first, unlocked when it is needed: it goes on from there, with what was typed still there
    await tester.tap(find.text('Swap'));
    await live();
    await tester.tap(find.text('Set my rate'));
    await live();
    await tester.enterText(find.byType(TextField).at(0), '1');
    await tester.enterText(find.byType(TextField).at(1), '2');
    await live();
    await tester.scrollUntilVisible(find.text('Create offer'), 150, scrollable: find.byType(Scrollable).first);
    await live();
    await tester.tap(find.text('Create offer'));
    await live();
    expect(shows('Unlock wallet'), isTrue);
    await tester.enterText(find.byType(TextField).last, _password);
    await tester.tap(find.widgetWithText(FilledButton, 'Unlock').last);
    await until('the review after unlocking', () => shows('Review offer'));
    await picture('unlocked');
    await tester.tap(find.text('Not now'));
    await live();
    await tester.drag(find.byType(Scrollable).first, const Offset(0, 1500));
    await live();
    expect([for (final i in [0, 1]) tester.widget<TextField>(find.byType(TextField).at(i)).controller!.text], ['1', '2']);
    await tester.enterText(find.byType(TextField).at(0), '');
    await tester.enterText(find.byType(TextField).at(1), '');
    await tester.drag(find.byType(Scrollable).first, const Offset(0, 1500));
    await live();
    await tester.tap(find.text('Swap now'));
    await until('the button for test coins', () => shows('Get test coins'));
    await tester.tap(find.text('Get test coins'));
    await until('the test coins', () => shows('Your balance: ') && !shows('Your balance: 0 '), secs: 240);
    // nobody offers RDD here: it says so, the button cannot be pressed, and what can be swapped is listed to pick from
    await until('the other swaps', () => shows('Nobody is offering RDD for LTC right now'));
    expect(tester.widget<FilledButton>(find.widgetWithText(FilledButton, 'No offers to take')).onPressed, isNull);
    await until('the offer in the list', () => shows('LTC to BTC'));
    final list = find.byType(Scrollable).first;
    final pick = find.bySemanticsLabel('Choose LTC to BTC');
    await tester.scrollUntilVisible(pick, 150, scrollable: list);
    await live();
    await picture('nobody');
    await tester.tap(pick);
    await live();
    await tester.drag(list, const Offset(0, 1500));
    await until('the offer', () => shows('Available: '));
    // half of what is free, by its button: less than half of the balance, as the network fee comes off first
    await until('the share buttons', () => shows('100% is '));
    // one offer picked from the list: it fills in what that offer takes
    expect(shows('Minimum: '), isTrue);
    await tester.scrollUntilVisible(find.text('Pick').first, 150, scrollable: list);
    await live();
    await picture('offers');
    await tester.tap(find.text('Pick').first);
    await live(1000);
    expect(tester.widget<TextField>(find.byType(TextField).first).controller!.text, isNotEmpty);
    await until('what the picked offer gives', () => tester.widget<TextField>(find.byType(TextField).at(1)).controller!.text.isNotEmpty);
    expect(find.text('Picked', skipOffstage: false), findsOneWidget);
    await picture('picked');
    await tester.tap(find.text('50%'));
    await live();
    expect(shows('50% of the '), isTrue);
    expect(tester.widget<TextField>(find.byType(TextField).first).controller!.text, isNotEmpty);
    await picture('share');
    await tester.enterText(find.byType(TextField).first, '5');
    // what comes back is shown at once, not only in the review
    String getting() => tester.widget<TextField>(find.byType(TextField).at(1)).controller!.text;
    await until('what 5 LTC gives', () => getting().isNotEmpty);
    expect(shows('arrives in your wallet, after the network fee'), isTrue);
    await picture('amount');

    // the usual rate and other people's offers, for setting your own
    await tester.tap(find.text('Set my rate'));
    await live();
    expect(shows('Usual rate: 1 '), isTrue);
    // filled in as a starting point, and again for another amount, until a person types their own
    expect(shows('Filled in at the usual rate'), isTrue);
    final filled = getting();
    expect(filled, isNotEmpty);
    await picture('filled');
    await tester.enterText(find.byType(TextField).first, '10');
    await live();
    expect(getting(), isNot(anyOf(isEmpty, filled)));
    await tester.enterText(find.byType(TextField).at(1), '3');
    await tester.enterText(find.byType(TextField).first, '5');
    await live();
    expect((getting(), shows('Filled in at the usual rate')), ('3', false));
    // the network fee comes out of it, and can be added so that all 3 arrive
    expect(shows('comes out of this: about 2.99'), isTrue);
    await tester.ensureVisible(find.text('Add the fee'));
    await live();
    await tester.tap(find.text('Add the fee'));
    await live();
    expect((getting().startsWith('3.0'), shows('About 3 ')), (true, true));
    await picture('fee');
    final use = find.text('Use this');
    await tester.scrollUntilVisible(use, 150, scrollable: list);
    await live();
    await tester.tap(use);
    await live();
    expect(getting(), filled);
    expect(shows('Your rate: 1 '), isTrue);
    await tester.drag(list, const Offset(0, -1500));
    await live();
    expect(shows("Other people's offers"), isTrue);
    await picture('rate');
    await tester.drag(list, const Offset(0, 1500));
    await live();
    await tester.tap(find.text('Swap now'));
    await live();

    // refused with a plain reason until the watchers have been found
    for (var turn = 0;; turn++) {
      await tester.ensureVisible(find.text('Review swap'));
      await live(100);
      await tester.tap(find.text('Review swap'));
      await until('a price', () => shows('Start swap (') || shows('Get a new price'));
      if (shows('Start swap (')) expect(shows('${getting()} BTC'), isTrue, reason: 'the review gives what the Swap page said');
      if (turn == 0) await picture('review');
      if (shows('Start swap (')) {
        await tester.tap(find.textContaining('Start swap ('));
        await live(100);
        if (turn == 0) await picture('starting');
        await until('the swap to begin or be refused', () => shows('Swap id') || shows('Get a new price'));
      }
      if (shows('Swap id')) break;
      await picture('refused');
      expect(turn, lessThan(8), reason: 'never started');
      await tester.tap(find.text('Not now'));
      await live(3000);
    }
    expect(serviceStarts, greaterThan(0));

    final seen = <String>{};
    final t = Stopwatch()..start();
    while (!shows('Done. You have your BTC.')) {
      expect(t.elapsed.inMinutes, lessThan(5), reason: 'never finished: $seen');
      expect(shows('did not go through'), isFalse);
      final step = tester.widgetList<ListTile>(find.byType(ListTile)).map((l) => (l.title as Text)).where((t) => t.style?.fontWeight == FontWeight.w600).map((t) => t.data!).join();
      if (step.isNotEmpty && seen.add(step)) {
        debugPrint('${t.elapsed.inSeconds} s: $step');
        await picture('step');
      }
      await live();
    }
    await picture('done');
    await tester.pageBack();
    await until('Home again', () => find.byType(NavigationBar).hitTestable().evaluate().isNotEmpty);
    await live();
    await picture('home');
    // the coins are there: the screen of the other coin now shows them
    await tester.tap(find.descendant(of: find.byType(NavigationBar), matching: find.text('Swap')));
    await live();
    await tester.tap(find.byType(DropdownButton<String>).first);
    await live();
    await tester.tap(find.text('BTC').last);
    await until('the Bitcoin', () => shows('Your balance: 0.09'));
    await picture('received');

    // an offer of its own: up only once published, listed on Home, and gone when cancelled
    final form = find.byType(Scrollable).first;
    await tester.drag(form, const Offset(0, 3000));
    await live();
    await tester.tap(find.text('Set my rate'));
    await live();
    await tester.tap(find.byType(DropdownButton<String>).at(1));
    await live();
    await tester.tap(find.text('LTC').last);
    await live();
    await tester.enterText(find.byType(TextField).at(0), '0.01');
    await tester.enterText(find.byType(TextField).at(1), '0.6');
    await live();
    await tester.scrollUntilVisible(find.text('Create offer'), 150, scrollable: form);
    await live();
    await picture('offer');
    await tester.tap(find.text('Create offer'));
    await until('what the offer would be', () => shows('as little as'));
    await picture('offer-review');
    bool isUp() => find.byType(NavigationBar).hitTestable().evaluate().isNotEmpty && !shows('Publishing');
    // refused, with the reason, while a block that just came is being read: pressed again, as a person would
    for (var turn = 0; !isUp(); turn++) {
      expect(turn, lessThan(8), reason: 'never published');
      await tester.tap(find.text('Publish offer'));
      await until('an answer', () => isUp() || (shows('Publish offer') && shows('still reading blocks')));
      if (!isUp()) await live(2000);
    }
    final home = find.byType(Scrollable).first;
    await tester.scrollUntilVisible(find.text('Send 0.01 BTC, get 0.6 LTC'), 200, scrollable: home);
    await until('that it is up', () => shows('Other people can take it now'));
    await live(4000); // the message at the bottom goes
    await picture('offer-up');
    await tester.ensureVisible(find.text('Cancel'));
    await live();
    await tester.tap(find.text('Cancel'));
    await until('the offer to be gone', () => !shows('Send 0.01 BTC'));

    // a payment from the same wallet: worked out, then sent, with its coins held back at once
    await tester.tap(find.descendant(of: find.byType(NavigationBar), matching: find.text('Wallet')));
    await live();
    await picture('wallet');
    await tester.scrollUntilVisible(find.text('Litecoin'), 200, scrollable: find.byType(Scrollable).first);
    await live();
    final send = find.descendant(of: find.ancestor(of: find.text('Litecoin'), matching: find.byType(Card)), matching: find.text('Send'));
    await tester.ensureVisible(send);
    await live();
    await tester.tap(send);
    await live(1000);
    final fields = find.descendant(of: find.byType(BottomSheet), matching: find.byType(TextField));
    await tester.enterText(fields.first, core.receiveAddress(words: core.generateWords(), coin: 'LTC'));
    await tester.enterText(fields.last, '1.25');
    await live();
    await tester.tap(find.text('Preview send LTC'));
    await until('the fee', () => shows('Network fee: '));
    await picture('send');
    await tester.tap(find.text('Confirm & send'));
    await until('the payment to leave', () => shows('Sent LTC'));
    await until('the payment in the list', () => shows('Sent 1.25'));
    await picture('sent');
    await until('its block', () => find.textContaining('1 conf').evaluate().isNotEmpty && !shows('not confirmed yet'));

    // locked, and then started again locked: balances and payments stay on screen, and nothing can be sent
    await live(12000); // what is shown is saved every 10 s
    await tester.drag(find.byType(Scrollable).first, const Offset(0, 5000)); // back to the top
    await live();
    await tester.tap(find.widgetWithText(TextButton, 'Lock'));
    await live(1000);
    expect(shows('Unlock wallet'), isTrue);
    await picture('locked-wallet');
    core.chainsStop();
    await tester.pumpWidget(const SizedBox());
    await tester.pumpWidget(const DexMobileApp());
    await until('the wallet to be found again', () => shows('Unlock'));
    await until('the balance on Home without unlocking', () => shows(' BTC') && shows('0.09992 BTC') && !shows('as of'), secs: 240);
    await picture('locked-home');
    await tester.tap(find.descendant(of: find.byType(NavigationBar), matching: find.text('Wallet')));
    await live(1000);
    expect(shows('Unlock wallet'), isTrue);
    await tester.scrollUntilVisible(find.textContaining('Sent 1.25'), 300, scrollable: find.byType(Scrollable).first);
    await live();
    await picture('locked-history');
    core.chainsStop();
  }, skip: !env.containsKey('DEX_LIVE'), timeout: const Timeout(Duration(minutes: 9)));
}
