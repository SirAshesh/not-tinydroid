package tinydroid;

import android.content.pm.PackageParser;
import java.io.File;
import java.util.*;

/**
 * Installed companion service packages that other apps talk to across package boundaries:
 * microG (GmsCore, ReVanced GmsCore, GsfProxy, FakeStore, UnifiedNlp) and any package
 * explicitly granted android.permission.FAKE_PACKAGE_SIGNATURE.
 * When none are installed this costs one int comparison and parses no extra APKs.
 */
public final class MicroG {
    public static final String FAKE_SIG = "android.permission.FAKE_PACKAGE_SIGNATURE";
    public static final String FAKE_META = "fake-signature";
    public static final String GMS = "com.google.android.gms";
    public static final String REVANCED_GMS = "app.revanced.android.gms";
    public static final String GSF = "com.google.android.gsf";
    public static final String VENDING = "com.android.vending";

    public static final String[] KNOWN = {
        GMS, REVANCED_GMS, GSF, VENDING,
        "org.microg.gms", "org.microg.nlp",
        "com.google.android.gms.location.history",
    };

    private static int seenTurn = -1;
    private static List<Apps.App> cached = Collections.emptyList();

    /** Called when apps are installed/removed or signature-spoofing grants change. */
    public static synchronized void invalidate() { seenTurn = -1; }

    public static boolean isKnown(String pkg) {
        if (pkg == null) return false;
        for (String k : KNOWN) if (k.equals(pkg)) return true;
        return false;
    }

    public static boolean isPeer(String pkg) {
        if (pkg == null || "android".equals(pkg)) return false;
        return isKnown(pkg) || Pm.grantsOf(pkg).contains(FAKE_SIG);
    }

    /** Installed peer packages. */
    public static synchronized List<Apps.App> installed() {
        if (seenTurn == Apps.turn) return cached;
        ArrayList<Apps.App> l = new ArrayList<>();
        for (Apps.App a : Apps.list()) if ((!a.system || isKnown(a.pkg)) && isPeer(a.pkg)) l.add(a);
        cached = l;
        seenTurn = Apps.turn;
        return l;
    }

    public static boolean hasAny() { return !installed().isEmpty(); }

    /** Installed peer packages other than `skip` (parsed lazily via Pm). */
    public static List<PackageParser.Package> packages(String skip) {
        List<Apps.App> apps = installed();
        if (apps.isEmpty()) return Collections.emptyList();
        ArrayList<PackageParser.Package> out = new ArrayList<>(apps.size());
        for (Apps.App a : apps) {
            if (a.pkg.equals(skip)) continue;
            PackageParser.Package p = Pm.get().peer(a.pkg);
            if (p != null) out.add(p);
        }
        return out;
    }

    /** Installed packages that request FAKE_PACKAGE_SIGNATURE (for Settings UI). */
    public static List<Apps.App> spoofable() {
        ArrayList<Apps.App> out = new ArrayList<>();
        for (Apps.App a : Apps.list()) {
            if (a.system && !isKnown(a.pkg)) continue;
            try {
                PackageParser.Package p = Pm.get().peer(a.pkg);
                if (p != null && p.requestedPermissions != null && p.requestedPermissions.contains(FAKE_SIG)) out.add(a);
            } catch (Exception e) { }
        }
        return out;
    }

    /** Is a specific package's FAKE_PACKAGE_SIGNATURE grant currently enabled? */
    public static boolean spoofing(String pkg) { return Pm.grantsOf(pkg).contains(FAKE_SIG); }

    public static void setSpoofing(String pkg, boolean on) {
        Pm.grants(pkg, g -> { if (on) g.add(FAKE_SIG); else g.remove(FAKE_SIG); });
        Pm.get().changed(pkg);
        invalidate();
    }

    /** Installed microG / GmsCore APK (if any). */
    public static Apps.App gmsApp() {
        for (String p : new String[] { GMS, REVANCED_GMS, "org.microg.gms" }) {
            Apps.App a = Apps.find(p);
            if (a != null) return a;
        }
        return null;
    }

    static boolean hasGrantFile(String pkg) { return new File(Pm.GRANTS, pkg).exists(); }
}
