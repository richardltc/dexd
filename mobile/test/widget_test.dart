import 'package:dex_mobile/main.dart';
import 'package:dex_mobile/src/rust_bridge.dart';
import 'package:flutter/material.dart';
import 'package:flutter_test/flutter_test.dart';

void main() {
  testWidgets('Swap From-To screen flips coins and toggles Swap now / Set my rate', (tester) async {
    tester.view.physicalSize = const Size(800, 1100);
    tester.view.devicePixelRatio = 1;
    addTearDown(tester.view.reset);
    await tester.pumpWidget(const DexMobileApp());

    // Opens on Home, which says what to do first.
    expect(find.text('Your coins'), findsOneWidget);
    expect(find.text('Create or restore a wallet'), findsOneWidget);
    await tester.tap(find.descendant(of: find.byType(NavigationBar), matching: find.text('Swap')));
    await tester.pumpAndSettle();

    expect(find.text('You send'), findsOneWidget);
    expect(find.text('You get'), findsOneWidget);
    expect(find.text('LTC → RDD'), findsOneWidget);
    expect(find.text('Review swap'), findsOneWidget);

    // Flipping coins swaps direction immediately.
    await tester.tap(find.byTooltip('Flip coins'));
    await tester.pumpAndSettle();
    expect(find.text('RDD → LTC'), findsOneWidget);

    // Switching to "Set my rate" updates primary button without Buy/Sell jargon.
    await tester.tap(find.text('Set my rate'));
    await tester.pumpAndSettle();
    await tester.scrollUntilVisible(find.text('Create offer'), 200, scrollable: find.byType(Scrollable).first);
    expect(find.text('Create offer'), findsOneWidget);

    // Navigates across Wallet, Home, and Settings tabs.
    await tester.tap(find.text('Wallet'));
    await tester.pumpAndSettle();
    expect(find.text('Create encrypted wallet'), findsOneWidget);
    expect(find.text('Restore from recovery words'), findsOneWidget);
    expect(find.text('Bitcoin'), findsOneWidget);
    expect(find.text('Receive'), findsWidgets);
    expect(find.text('Send'), findsWidgets);
    expect(find.text('Litecoin'), findsOneWidget);
    await tester.scrollUntilVisible(find.text('ReddCoin'), 200);
    expect(find.text('ReddCoin'), findsOneWidget);
    await tester.scrollUntilVisible(find.text('Divi'), 200);
    expect(find.text('Divi'), findsOneWidget);

    await tester.tap(find.text('Home'));
    await tester.pumpAndSettle();
    await tester.scrollUntilVisible(find.text('Not connected to other people yet'), 200);
    await tester.ensureVisible(find.text('Not connected to other people yet'));
    await tester.pumpAndSettle();
    await tester.tap(find.text('Not connected to other people yet'));
    await tester.pumpAndSettle();
    await tester.drag(find.byType(ListView).first, const Offset(0, -400));
    await tester.pumpAndSettle();
    expect(find.text('The network'), findsOneWidget);

    await tester.tap(find.text('Settings'));
    await tester.pumpAndSettle();
    expect(find.text('App version'), findsOneWidget);
    expect(find.text('$appVersion (build $appBuild)'), findsOneWidget);
  });
}
