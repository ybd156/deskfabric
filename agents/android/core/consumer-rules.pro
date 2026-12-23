# rd-core consumer ProGuard rules (library is consumed as source in this repo;
# keep the accessibility service entry point and protocol DTOs if minified).
-keep class com.remotedesktop.core.nonroot.RdAccessibilityService { *; }
-keep class com.remotedesktop.core.protocol.** { *; }
