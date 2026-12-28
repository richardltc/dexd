import 'package:dex_mobile/src/people.dart';
import 'package:dex_mobile/src/swaps.dart';
import 'package:flutter/material.dart';
import 'package:flutter_test/flutter_test.dart';

const kay = 'K7QF-2M9X-4TRB-8WHC', other = 'TV52-9Q6X-VJ4D-AX9E';

void main() {
  test('a person is shown by the name you gave them, or by their code', () {
    expect(const Person(kay, null, 0).text, kay);
    expect(const Person(kay, 'Kay', 1).text, 'Kay ✓ · 1 swap with you');
    expect(const Person(kay, 'Kay', 4).spoken, 'Kay, saved · 4 swaps with you');
    expect(Person.maybe(null), isNull);
  });

  testWidgets('the People page saves, removes, filters and keeps the ID', (tester) async {
    tester.view.physicalSize = const Size(1080, 3000);
    tester.view.devicePixelRatio = 2.75;
    addTearDown(tester.view.reset);
    final names = <String, String?>{other: null};
    var only = false;
    final calls = <String>[];
    Future<dynamic> call(String method, Map<String, dynamic> p) async {
      calls.add('$method ${p.values.join(' ')}'.trim());
      Map<String, dynamic> person(String c) => {'code': c, 'name': names[c], 'swaps_done': c == other ? 2 : 0};
      switch (method) {
        case 'people.save':
          if (p['code'] == 'bad') throw const SwapError('this is not a dexd code', 'hint');
          names[p['code'] as String] = p['name'] as String;
          return person(p['code'] as String);
        case 'people.remove':
          return names.remove(p['code']) != null;
        case 'people.id_backup':
          return {'code': kay, 'backup': 'dexd-id:00ff'};
        case 'people.id_restore':
          return other;
        case 'people.only_saved':
          only = p['enabled'] as bool;
      }
      return {'code': kay, 'only_saved': only, 'people': [for (final c in names.keys) person(c)]};
    }

    await tester.pumpWidget(MaterialApp(home: PeoplePage(call: call)));
    await tester.pumpAndSettle();
    expect(find.text(kay), findsOneWidget);
    expect(find.text('$other · 2 swaps with you'), findsOneWidget);
    expect(find.text('Not saved'), findsOneWidget);

    // someone new: a mistake is told in place, and what was typed stays
    await tester.tap(find.text('Save someone'));
    await tester.pumpAndSettle();
    await tester.enterText(find.widgetWithText(TextField, 'Their code'), 'bad');
    await tester.enterText(find.widgetWithText(TextField, 'Name'), 'Tamas');
    await tester.tap(find.widgetWithText(FilledButton, 'Save'));
    await tester.pumpAndSettle();
    expect(find.text('this is not a dexd code'), findsOneWidget);
    await tester.tap(find.text('Cancel'));
    await tester.pumpAndSettle();

    // one you have swapped with: the code is there already
    await tester.tap(find.widgetWithText(TextButton, 'Save'));
    await tester.pumpAndSettle();
    await tester.enterText(find.widgetWithText(TextField, 'Name'), 'Tamas');
    await tester.tap(find.widgetWithText(FilledButton, 'Save'));
    await tester.pumpAndSettle();
    expect(find.text('Tamas ✓ · 2 swaps with you'), findsOneWidget);

    await tester.tap(find.byType(Switch));
    await tester.pumpAndSettle();
    expect(calls, contains('people.only_saved true'));
    expect(tester.widget<Switch>(find.byType(Switch)).value, isTrue);

    await tester.tap(find.text('Make a backup'));
    await tester.pumpAndSettle();
    await tester.enterText(find.widgetWithText(TextField, 'Password'), 'correct horse');
    await tester.enterText(find.widgetWithText(TextField, 'The same again'), 'correct hoarse');
    await tester.tap(find.text('Make it'));
    await tester.pumpAndSettle();
    expect(find.text('The two passwords are not the same.'), findsOneWidget);
    expect(calls.where((c) => c.startsWith('people.id_backup')), isEmpty);
    await tester.enterText(find.widgetWithText(TextField, 'The same again'), 'correct horse');
    await tester.tap(find.text('Make it'));
    await tester.pumpAndSettle();
    expect(find.text('dexd-id:00ff'), findsOneWidget);
    await tester.tap(find.text('Close'));
    await tester.pumpAndSettle();

    await tester.tap(find.text('Use a backup'));
    await tester.pumpAndSettle();
    await tester.enterText(find.widgetWithText(TextField, 'The backup text'), 'dexd-id:00ff');
    await tester.enterText(find.widgetWithText(TextField, "The backup's password"), 'correct horse');
    await tester.tap(find.text('Use it'));
    await tester.pumpAndSettle();
    expect(calls, contains('people.id_restore dexd-id:00ff correct horse'));
    expect(find.text('Your ID is now $other.'), findsOneWidget);
    expect(tester.takeException(), isNull);
  });
}
