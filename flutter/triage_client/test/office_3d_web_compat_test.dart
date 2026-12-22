import 'package:flutter/foundation.dart' show TargetPlatform, kIsWeb;
import 'package:flutter_test/flutter_test.dart';
import 'package:triage_client/widgets/office_3d_texture_view.dart';

void main() {
  test('isPlatformOffice3dSupported enables web, macOS, and Android', () {
    expect(
      isPlatformOffice3dSupported(isWeb: true, platform: TargetPlatform.linux),
      isTrue,
    );
    expect(
      isPlatformOffice3dSupported(isWeb: false, platform: TargetPlatform.macOS),
      isTrue,
    );
    expect(
      isPlatformOffice3dSupported(
        isWeb: false,
        platform: TargetPlatform.android,
      ),
      isTrue,
    );
    expect(
      isPlatformOffice3dSupported(isWeb: false, platform: TargetPlatform.linux),
      isFalse,
    );
    expect(
      isPlatformOffice3dSupported(
        isWeb: false,
        platform: TargetPlatform.windows,
      ),
      isFalse,
    );
    expect(
      isPlatformOffice3dSupported(isWeb: false, platform: TargetPlatform.iOS),
      isFalse,
    );
  });

  test(
    'default controller returns null gracefully when web bridge is absent',
    () async {
      final controller = createDefaultOffice3dController();
      if (kIsWeb) {
        final id = await controller.create(width: 128, height: 128);
        expect(id, isNull);
        await controller.disposeTexture();
      } else {
        expect(controller, isA<Office3DTextureController>());
      }
    },
  );
}
