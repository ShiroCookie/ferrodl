package dev.ferrodl.app;

import android.app.Activity;
import android.content.Context;
import android.content.Intent;
import java.io.File;
import java.io.FileOutputStream;
import java.io.IOException;
import java.nio.charset.StandardCharsets;

/**
 * Startet den Player und nimmt seine Rueckmeldung entgegen (mpv: "position"/"duration" in
 * Millisekunden; ohne Position ist das Video bis zum Ende gelaufen).
 * Sie wird an eine Datei angehaengt, die Rust einliest: so geht sie auch dann nicht verloren,
 * wenn FerroDL inzwischen beendet wurde.
 */
final class Player {
    static final int REQUEST = 7;
    /** Zuletzt gestartet: Dateipfad oder Stream-Adresse */
    private static String last = "";

    private Player() {}

    static void start(Activity a, Intent v, String key, int position) {
        if (position > 0) v.putExtra("position", position);
        last = key;
        a.startActivityForResult(v, REQUEST);
    }

    static void finished(Context ctx, int result, Intent data) {
        // Apps ohne Rueckmeldung liefern CANCELED ohne Daten: dann nichts merken
        boolean known = data != null && data.hasExtra("position");
        if (!known && (result != Activity.RESULT_OK || data == null)) return;
        String key = last;
        if (data.getData() != null) {
            // eigener content://-Link: Pfad steht im zweiten Teil (siehe FileProvider)
            java.util.List<String> seg = data.getData().getPathSegments();
            boolean file = FileProvider.AUTHORITY.equals(data.getData().getAuthority()) && seg.size() == 2;
            key = file ? seg.get(1) : data.getDataString();
        }
        int pos = known ? data.getIntExtra("position", 0) : -1;
        String line = pos + "\t" + data.getIntExtra("duration", 0) + "\t" + key.replace('\n', ' ') + "\n";
        try (FileOutputStream o = new FileOutputStream(new File(ctx.getFilesDir(), "player_results.txt"), true)) {
            o.write(line.getBytes(StandardCharsets.UTF_8));
        } catch (IOException e) {
            android.util.Log.w("FerroDL", "Position nicht gespeichert: " + e);
        }
    }
}
