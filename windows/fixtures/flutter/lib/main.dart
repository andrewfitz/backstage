import 'dart:ui' show SemanticsRole;

import 'package:desktop_multi_window/desktop_multi_window.dart';
import 'package:material_ui/material_ui.dart';
import 'package:flutter/semantics.dart' show SemanticsBinding, SemanticsHandle;

import 'tone.dart';

const _secondWindowArgument = 'second-window';

void main(List<String> arguments) {
  WidgetsFlutterBinding.ensureInitialized();
  final isSecond =
      arguments.length == 3 &&
      arguments.first == 'multi_window' &&
      arguments.last == _secondWindowArgument;
  final WindowController? second = isSecond
      ? WindowController.fromWindowId(arguments[1])
      : null;
  runApp(FixtureApp(second: second));
}

class FixtureApp extends StatefulWidget {
  const FixtureApp({super.key, this.second});

  final WindowController? second;

  @override
  State<FixtureApp> createState() => _FixtureAppState();
}

class _FixtureAppState extends State<FixtureApp> {
  final SemanticsHandle _semantics = SemanticsBinding.instance
      .ensureSemantics();

  @override
  void dispose() {
    _semantics.dispose();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) {
    final second = widget.second;
    return MaterialApp(
      title: second == null ? 'Backstage Flutter' : 'Second Window',
      debugShowCheckedModeBanner: false,
      home: second == null
          ? const FixtureHome()
          : Scaffold(
              body: Center(
                child: Column(
                  mainAxisSize: MainAxisSize.min,
                  children: [
                    const Text('Second window content'),
                    FilledButton(
                      onPressed: second.hide,
                      child: const Text('Close Second Window'),
                    ),
                  ],
                ),
              ),
            ),
    );
  }
}

class FixtureHome extends StatefulWidget {
  const FixtureHome({super.key});

  @override
  State<FixtureHome> createState() => _FixtureHomeState();
}

class _FixtureHomeState extends State<FixtureHome> {
  int _count = 0;
  String? _selectedItem;
  bool _openingSecondWindow = false;

  Future<void> _openSecondWindow() async {
    if (_openingSecondWindow) return;
    _openingSecondWindow = true;
    try {
      final existing = await WindowController.getAll();
      for (final controller in existing) {
        if (controller.arguments == _secondWindowArgument) {
          await controller.show();
          return;
        }
      }
      final controller = await WindowController.create(
        const WindowConfiguration(
          arguments: _secondWindowArgument,
          hiddenAtLaunch: true,
        ),
      );
      await controller.show();
    } finally {
      _openingSecondWindow = false;
    }
  }

  Future<void> _openDialog() => showDialog<void>(
    context: context,
    builder: (context) => AlertDialog(
      semanticLabel: 'Fixture Dialog',
      title: const Text('Fixture Dialog'),
      content: const Text('Dialog content'),
      actions: [
        TextButton(
          onPressed: () => Navigator.of(context).pop(),
          child: const Text('Close Dialog'),
        ),
      ],
    ),
  );

  @override
  Widget build(BuildContext context) {
    final actions = <String, VoidCallback>{
      'Open Dialog': _openDialog,
      'Open Second Window': _openSecondWindow,
      'Play Tone': playFixtureTone,
    };

    return Scaffold(
      body: Column(
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: [
          MenuBar(
            children: [
              SubmenuButton(
                menuChildren: [
                  for (final action in actions.entries)
                    MenuItemButton(
                      onPressed: action.value,
                      child: Text(action.key),
                    ),
                ],
                child: const Text('Fixture'),
              ),
            ],
          ),
          Expanded(
            child: SingleChildScrollView(
              padding: const EdgeInsets.all(12),
              child: Column(
                crossAxisAlignment: CrossAxisAlignment.start,
                spacing: 8,
                children: [
                  SizedBox(
                    width: 96,
                    height: 48,
                    child: ColoredBox(
                      color: Color(_count.isEven ? 0xFFEA34B9 : 0xFF24C78F),
                    ),
                  ),
                  Semantics(
                    label: 'Counter',
                    value: '$_count',
                    tooltip: 'Counter: $_count',
                    excludeSemantics: true,
                    child: Text('Counter: $_count'),
                  ),
                  FilledButton(
                    onPressed: () => setState(() => _count++),
                    child: const Text('Increment'),
                  ),
                  const TextField(
                    decoration: InputDecoration(labelText: 'Text'),
                  ),
                  const TextField(
                    obscureText: true,
                    autocorrect: false,
                    enableSuggestions: false,
                    decoration: InputDecoration(labelText: 'Password'),
                  ),
                  Semantics(
                    container: true,
                    explicitChildNodes: true,
                    role: SemanticsRole.list,
                    label: 'Items',
                    child: Column(
                      children: [
                        for (final item in ['Alpha', 'Beta', 'Gamma'])
                          Semantics(
                            role: SemanticsRole.listItem,
                            child: ListTile(
                              dense: true,
                              title: Text(item),
                              selected: _selectedItem == item,
                              onTap: () => setState(() => _selectedItem = item),
                            ),
                          ),
                      ],
                    ),
                  ),
                  Wrap(
                    spacing: 8,
                    runSpacing: 4,
                    children: [
                      for (final action in actions.entries)
                        OutlinedButton(
                          onPressed: action.value,
                          child: Text(action.key),
                        ),
                    ],
                  ),
                ],
              ),
            ),
          ),
        ],
      ),
    );
  }
}
