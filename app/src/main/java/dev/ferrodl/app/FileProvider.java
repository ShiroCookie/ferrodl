package dev.ferrodl.app;

import android.content.ContentProvider;
import android.content.ContentValues;
import android.database.Cursor;
import android.database.MatrixCursor;
import android.net.Uri;
import android.os.ParcelFileDescriptor;
import android.provider.OpenableColumns;
import android.webkit.MimeTypeMap;
import java.io.File;
import java.io.FileNotFoundException;
import java.io.IOException;
import java.util.Collections;
import java.util.HashSet;
import java.util.Locale;
import java.util.Set;

/**
 * Gibt fertige Downloads an andere Apps (z. B. mpv) weiter: "Oeffnen" erzeugt einen
 * content://-Link und erlaubt der Ziel-App, genau diese Datei zu lesen.
 *
 * Sicherheit:
 * - nicht exportiert: andere Apps erreichen nur Links, die FerroDL ihnen ausdruecklich
 *   freigibt (FLAG_GRANT_READ_URI_PERMISSION)
 * - es werden nur Dateien ausgeliefert, die der Nutzer per "Oeffnen" gewaehlt hat
 *   (Liste im Speicher, kanonische Pfade, also keine Tricks mit ".." oder Symlinks)
 * - nur lesen; nie etwas aus den internen App-Daten
 */
public class FileProvider extends ContentProvider {
    static final String AUTHORITY = "dev.ferrodl.app.files";
    private static final Set<String> allowed = Collections.synchronizedSet(new HashSet<String>());

    /** Datei freigeben und Link dafuer liefern; null, wenn nicht erlaubt. */
    static Uri allow(android.content.Context ctx, File f) {
        try {
            File c = f.getCanonicalFile();
            if (!c.isFile() || isPrivate(ctx, c)) return null;
            allowed.add(c.getPath());
            return new Uri.Builder().scheme("content").authority(AUTHORITY)
                    .appendPath("f").appendPath(c.getPath()).build();
        } catch (IOException e) {
            return null;
        }
    }

    private static boolean isPrivate(android.content.Context ctx, File c) throws IOException {
        String p = c.getPath() + "/";
        String data = ctx.getApplicationInfo().dataDir;
        return data != null && p.startsWith(new File(data).getCanonicalPath() + "/");
    }

    static String mimeOf(String name) {
        String n = name.toLowerCase(Locale.ROOT);
        int dot = n.lastIndexOf('.');
        String ext = dot >= 0 ? n.substring(dot + 1) : "";
        switch (ext) {
            case "mkv": return "video/x-matroska";
            case "webm": return "video/webm";
            case "mp4": return "video/mp4";
            case "m4a": return "audio/mp4";
            case "opus": case "ogg": return "audio/ogg";
            case "mp3": return "audio/mpeg";
            case "flac": return "audio/flac";
        }
        String m = MimeTypeMap.getSingleton().getMimeTypeFromExtension(ext);
        return m != null ? m : "application/octet-stream";
    }

    /** Pfad aus dem Link, nur wenn freigegeben */
    private File fileFor(Uri uri) throws FileNotFoundException {
        java.util.List<String> seg = uri.getPathSegments();
        if (seg.size() != 2 || !"f".equals(seg.get(0))) throw new FileNotFoundException("Ungueltiger Link");
        try {
            File c = new File(seg.get(1)).getCanonicalFile();
            if (!allowed.contains(c.getPath()) || !c.isFile() || isPrivate(getContext(), c)) {
                throw new FileNotFoundException("Nicht freigegeben");
            }
            return c;
        } catch (IOException e) {
            throw new FileNotFoundException("Nicht lesbar");
        }
    }

    @Override
    public boolean onCreate() {
        return true;
    }

    @Override
    public ParcelFileDescriptor openFile(Uri uri, String mode) throws FileNotFoundException {
        if (!"r".equals(mode)) throw new SecurityException("Nur lesen erlaubt");
        return ParcelFileDescriptor.open(fileFor(uri), ParcelFileDescriptor.MODE_READ_ONLY);
    }

    @Override
    public String getType(Uri uri) {
        java.util.List<String> seg = uri.getPathSegments();
        return seg.size() == 2 ? mimeOf(seg.get(1)) : null;
    }

    @Override
    public Cursor query(Uri uri, String[] projection, String selection, String[] args, String sort) {
        File f;
        try {
            f = fileFor(uri);
        } catch (FileNotFoundException e) {
            return null;
        }
        MatrixCursor c = new MatrixCursor(new String[] {OpenableColumns.DISPLAY_NAME, OpenableColumns.SIZE});
        c.addRow(new Object[] {f.getName(), f.length()});
        return c;
    }

    @Override
    public Uri insert(Uri uri, ContentValues values) {
        throw new UnsupportedOperationException();
    }

    @Override
    public int delete(Uri uri, String selection, String[] args) {
        throw new UnsupportedOperationException();
    }

    @Override
    public int update(Uri uri, ContentValues values, String selection, String[] args) {
        throw new UnsupportedOperationException();
    }
}
