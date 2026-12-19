# JNA resolves native library symbols and structure layout/field names by
# reflection at runtime. Obfuscating or stripping any of this breaks the
# Rust FFI boundary in release builds only (debug is not minified), so keep
# the whole library plus everything the core ABI touches by name.

# JNA itself (Callback proxies, Structure machinery, Native.load).
-keep class com.sun.jna.** { *; }
-keep interface com.sun.jna.** { *; }
# JNA's optional AWT integration is desktop-only; Android has no java.awt.
-dontwarn java.awt.**

# CoreLib method names ARE the exported C symbols JNA looks up.
-keep interface com.riskymh.markdownify.CoreLib { *; }

# C size_t wrapper used inside structures.
-keep class com.riskymh.markdownify.SizeT { *; }

# Every Md* structure (MdStr, MdBytes, MdEvent, MdBatch, MdFolderReport,
# MdFileClass, MdCapabilities, MdLayout): @FieldOrder strings name the
# fields, so all fields must survive with their names.
-keep class com.riskymh.markdownify.Md* extends com.sun.jna.Structure { *; }

# Callback interfaces are implemented by runtime proxies and invoked from
# native threads: HostFree-, Ocr-, Segment-, Transcriber-, PdfRender-,
# MediaMetadata- and EventCallback.
-keep interface com.riskymh.markdownify.*Callback { *; }

# ML Kit (OCR / GenAI speech) loads its model wrappers reflectively; R8
# stripping or renaming them fails at runtime with null lookups.
-keep class com.google.mlkit.** { *; }
-dontwarn com.google.mlkit.**
-keep class com.google.android.gms.** { *; }

# JNA reaches the core through native methods.
-keepclasseswithmembernames class * {
    native <methods>;
}

# Belt-and-braces JNA keeps: any Structure subclass at any inheritance
# depth (nested ByValue/ByReference too) and any Callback implementation,
# plus annotation/generic metadata. Broad but cheap: these classes are
# already kept above; this just makes the rules future-proof.
-keepattributes Signature,InnerClasses,EnclosingMethod,*Annotation*
-keep class * extends com.sun.jna.Structure { *; }
-keepclassmembers class * extends com.sun.jna.Structure {
    public <init>();
    <fields>;
}
-keep class * implements com.sun.jna.Callback { *; }
