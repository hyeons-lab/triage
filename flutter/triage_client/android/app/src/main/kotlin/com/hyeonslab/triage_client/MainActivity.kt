package com.hyeonslab.triage_client

import io.flutter.embedding.android.FlutterActivity
import io.flutter.embedding.engine.FlutterEngine

class MainActivity : FlutterActivity() {
  private var office3DPlugin: Office3DTexturePlugin? = null

  override fun configureFlutterEngine(flutterEngine: FlutterEngine) {
    super.configureFlutterEngine(flutterEngine)
    office3DPlugin?.dispose()
    office3DPlugin = Office3DTexturePlugin.register(flutterEngine)
  }

  override fun cleanUpFlutterEngine(flutterEngine: FlutterEngine) {
    office3DPlugin?.dispose()
    office3DPlugin = null
    super.cleanUpFlutterEngine(flutterEngine)
  }
}
