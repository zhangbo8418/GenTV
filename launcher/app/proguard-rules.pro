# Shrink and optimise, but keep class and method names: the size win comes from dropping unused
# AndroidX code, not from renaming, and readable stack traces matter more in a sideloaded app
# where crash reports arrive as screenshots.
#
# Guava is the exception. Some TV firmware (Tmall MagicBox) ships its own com.google.common on the
# boot class path, and the system's copy wins over ours. R8 also merges unrelated classes into
# Guava's, so Home failed with an IllegalAccessError while creating its RecyclerView. Moving Guava
# to a package of our own keeps both apart.
-keep,allowshrinking,allowoptimization,allowaccessmodification class !com.google.common.**,** { *; }
-repackageclasses com.gentv.tv.shaded

-dontwarn okhttp3.**
-dontwarn okio.**
-keep public class com.gentv.tv.R$* { public static final int *; }
