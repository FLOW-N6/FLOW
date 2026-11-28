"""Seed fixtures for the Android system package (`android`, system_server files under data/system*).

accounts_ce.db / accounts_de.db: tables after AOSP AccountsDb (columns ALEAPP accounts_ce.py /
accounts_de.py read plus realistic neighbours). XML files: plain-text XML as written by Android
before ABX (Android Binary XML, Android 12+); ABX files are not covered by these seeds.
Account names are plain user names (no e-mail form): in the record and in the UNIQUE(name, type)
index the name is directly followed by the type text, which an e-mail domain would run into.
All values synthetic.
"""

from _common import report, sqlite_fixture, text_fixture, unix_ms

PKG = "android"

ACCOUNTS_CE_SCHEMA = """
CREATE TABLE android_metadata (locale TEXT);
CREATE TABLE accounts (_id INTEGER PRIMARY KEY, name TEXT NOT NULL, type TEXT NOT NULL, password TEXT, UNIQUE(name, type));
CREATE TABLE authtokens (_id INTEGER PRIMARY KEY AUTOINCREMENT, accounts_id INTEGER NOT NULL, type TEXT NOT NULL,
  authtoken TEXT, UNIQUE (accounts_id, type));
CREATE TABLE extras (_id INTEGER PRIMARY KEY AUTOINCREMENT, accounts_id INTEGER, key TEXT NOT NULL, value TEXT, UNIQUE(accounts_id, key));
"""

ACCOUNTS_DE_SCHEMA = """
CREATE TABLE android_metadata (locale TEXT);
CREATE TABLE accounts (_id INTEGER PRIMARY KEY, name TEXT NOT NULL, type TEXT NOT NULL, previous_name TEXT,
  last_password_entry_time_millis_epoch INTEGER DEFAULT 0, UNIQUE(name, type));
CREATE TABLE grants (accounts_id INTEGER NOT NULL, auth_token_type STRING NOT NULL, uid INTEGER NOT NULL,
  UNIQUE (accounts_id, auth_token_type, uid));
CREATE TABLE visibility (accounts_id INTEGER NOT NULL, _package TEXT NOT NULL, value INTEGER, PRIMARY KEY(accounts_id, _package));
CREATE TABLE shared_accounts (_id INTEGER PRIMARY KEY AUTOINCREMENT, name TEXT NOT NULL, type TEXT NOT NULL, UNIQUE(name, type));
CREATE TABLE debug_table (_id INTEGER, action_type TEXT, time TEXT, caller_uid INTEGER, table_name TEXT,
  primary_key INTEGER PRIMARY KEY);
"""


def accounts() -> list:
    acc = [
        dict(_id=1, name="tamsin.velloway", type="com.google", password=None),
        dict(_id=2, name="Tamsin V", type="com.example.chat", password=None),
        dict(_id=3, name="orrin.quale", type="com.example.mail", password="tok-0f3a"),
    ]
    tokens = [
        dict(_id=1, accounts_id=1, type="oauth2:https://www.example.com/auth/drive", authtoken="ya00.synthetic-token-0001"),
        dict(_id=2, accounts_id=1, type="SID", authtoken="sid-synthetic-0002"),
        dict(_id=3, accounts_id=3, type="mail", authtoken="mailtok-synthetic-0003"),
    ]
    acc_de = [
        dict(_id=1, name="tamsin.velloway", type="com.google", last_password_entry_time_millis_epoch=unix_ms(1, 14, 9, 0, 0)),
        dict(_id=2, name="Tamsin V", type="com.example.chat", last_password_entry_time_millis_epoch=unix_ms(2, 2, 18, 30, 0)),
        dict(_id=3, name="orrin.quale", type="com.example.mail", last_password_entry_time_millis_epoch=unix_ms(3, 9, 7, 45, 0)),
    ]
    debug = [
        dict(primary_key=1, _id=1, action_type="action_account_add", time="2026-01-14 09:00:02", caller_uid=1000, table_name="accounts"),
        dict(primary_key=2, _id=2, action_type="action_account_add", time="2026-02-02 18:30:11", caller_uid=10187, table_name="accounts"),
        dict(primary_key=3, _id=3, action_type="action_set_password", time="2026-03-09 07:45:30", caller_uid=10201, table_name="accounts"),
        dict(primary_key=4, _id=4, action_type="action_account_remove", time="2026-03-20 21:10:05", caller_uid=1000, table_name="accounts"),
    ]
    return [
        sqlite_fixture(PKG, "data/system_ce/0/accounts_ce.db", ACCOUNTS_CE_SCHEMA, {"accounts": acc, "authtokens": tokens}),
        sqlite_fixture(PKG, "data/system_de/0/accounts_de.db", ACCOUNTS_DE_SCHEMA, {"accounts": acc_de, "debug_table": debug}),
    ]


def packages_xml() -> str:
    # ft/it/ut: Unix ms as lower-case hex, as PackageManager writes them in text XML.
    def hx(v: int) -> str:
        return format(v, "x")

    pk = [
        ("com.example.chat", "/data/app/~~Qx1/com.example.chat-AbC==", unix_ms(1, 20, 10, 0, 0), unix_ms(1, 20, 10, 0, 5),
         unix_ms(4, 2, 3, 15, 0), "com.android.vending", "1450012", "10187"),
        ("com.example.mail", "/data/app/~~Rt2/com.example.mail-DeF==", unix_ms(2, 11, 14, 30, 0), unix_ms(2, 11, 14, 30, 2),
         unix_ms(2, 11, 14, 30, 2), "com.android.vending", "88", "10201"),
        ("org.example.sideload", "/data/app/~~Zz9/org.example.sideload-GhI==", unix_ms(3, 5, 22, 1, 0), unix_ms(3, 5, 22, 1, 1),
         unix_ms(3, 5, 22, 1, 1), "com.android.packageinstaller", "3", "10233"),
    ]
    lines = ["<?xml version='1.0' encoding='utf-8' standalone='yes' ?>", "<packages>",
             '    <version sdkVersion="30" databaseVersion="3" fingerprint="example/testdevice/testdevice:11/RQ0A.260101.001/1:user/release-keys" />']
    for name, path, ft, it, ut, installer, version, uid in pk:
        lines.append(
            f'    <package name="{name}" codePath="{path}" nativeLibraryPath="{path}/lib" publicFlags="944291398" '
            f'privateFlags="-1946152960" ft="{hx(ft)}" it="{hx(it)}" ut="{hx(ut)}" version="{version}" userId="{uid}" '
            f'installer="{installer}" installOriginator="{installer}">')
        lines.append('        <sigs count="1" schemeVersion="2"><cert index="0" /></sigs>')
        lines.append("    </package>")
    lines.append("</packages>")
    return "\n".join(lines) + "\n"


def user_xml() -> str:
    return (
        "<?xml version='1.0' encoding='utf-8' standalone='yes' ?>\n"
        f'<user id="0" serialNumber="0" flags="3091" type="android.os.usertype.full.SYSTEM" created="{unix_ms(1, 2, 8, 0, 0)}" '
        f'lastLoggedIn="{unix_ms(4, 22, 7, 12, 0)}" lastEnteredForeground="{unix_ms(4, 22, 7, 12, 3)}" '
        'lastLoggedInFingerprint="example/testdevice/testdevice:11/RQ0A.260101.001/1:user/release-keys" profileBadge="0">\n'
        "    <name>Owner</name>\n"
        "    <restrictions />\n"
        "</user>\n"
    )


def install_sessions_xml() -> str:
    s = [
        (101, unix_ms(3, 5, 22, 0, 40), unix_ms(3, 5, 22, 1, 0), unix_ms(3, 5, 22, 0, 58), "org.example.sideload", "Sideload Demo",
         "com.android.packageinstaller", "com.example.files", 1, 10045, 7340032),
        (102, unix_ms(4, 2, 3, 14, 10), unix_ms(4, 2, 3, 15, 0), unix_ms(4, 2, 3, 14, 55), "com.example.chat", "Example Chat",
         "com.android.vending", "com.android.vending", 2, 10098, 31457280),
    ]
    lines = ["<?xml version='1.0' encoding='utf-8' standalone='yes' ?>", "<sessions>"]
    for sid, cr, up, cm, pkg, label, inst, init, mode, uid, size in s:
        lines.append(
            f'    <session sessionId="{sid}" userId="0" installerPackageName="{inst}" installInitiatingPackageName="{init}" '
            f'installerUid="{uid}" createdMillis="{cr}" updatedMillis="{up}" committedMillis="{cm}" '
            f'sessionStageDir="/data/app/vmdl{sid}.tmp" prepared="true" committed="true" mode="{mode}" '
            f'installLocation="1" sizeBytes="{size}" appPackageName="{pkg}" appLabel="{label}" />')
    lines.append("</sessions>")
    return "\n".join(lines) + "\n"


def adb_keys_xml() -> str:
    keys = [
        ("QAAAAFsyntheticKeyMaterialOnlyForTests0001AAAA== analyst@lab-ws01.test", unix_ms(4, 18, 15, 20, 0)),
        ("QAAAAFsyntheticKeyMaterialOnlyForTests0002BBBB== builder@ci-runner.test", unix_ms(4, 25, 9, 2, 0)),
    ]
    lines = ["<?xml version='1.0' encoding='utf-8' standalone='yes' ?>", '<keyStore version="1">']
    for k, t in keys:
        lines.append(f'    <adbKey key="{k}" lastConnection="{t}" />')
    lines.append("</keyStore>")
    return "\n".join(lines) + "\n"


WIFI_CONFIGS_SCHEMA = """
CREATE TABLE android_metadata (locale TEXT);
CREATE TABLE configs (_ID INTEGER PRIMARY KEY AUTOINCREMENT, CONFIG_KEY TEXT NOT NULL, NETWORK_SCORE INTEGER DEFAULT 0,
  CAPTIVE_PORTAL INTEGER DEFAULT 0, LOCK_DOWN INTEGER DEFAULT 0, NO_INTERNET_ACCESS_EXPECTED INTEGER DEFAULT 0,
  CREATION_TIME TEXT, NETWORK_DISABLE_REASON INTEGER DEFAULT 0);
"""

WIFI_GEOFENCE_SCHEMA = """
CREATE TABLE android_metadata (locale TEXT);
CREATE TABLE geofence_wifi (_id INTEGER PRIMARY KEY AUTOINCREMENT, time INTEGER, time_major INTEGER, config_key TEXT,
  bssid TEXT, latitude DOUBLE DEFAULT 1000.0, longitude DOUBLE DEFAULT 1000.0, latitude_major DOUBLE DEFAULT 1000.0,
  longitude_major DOUBLE DEFAULT 1000.0, location_id INTEGER, network_id INTEGER);
"""


def samsung_wifi() -> list:
    configs = [
        dict(CONFIG_KEY='"Harbour Cafe Guest"NONE', NETWORK_SCORE=60, CAPTIVE_PORTAL=1, CREATION_TIME=str(unix_ms(2, 14, 12, 0, 0))),
        dict(CONFIG_KEY='"Velloway Home"WPA_PSK', NETWORK_SCORE=85, CAPTIVE_PORTAL=0, CREATION_TIME=str(unix_ms(1, 3, 18, 0, 0))),
        dict(CONFIG_KEY='"Office-5G"WPA_EAP', NETWORK_SCORE=70, LOCK_DOWN=1, NO_INTERNET_ACCESS_EXPECTED=0, CREATION_TIME="0"),
    ]
    geo = [
        dict(time=unix_ms(3, 14, 12, 5, 0), time_major=unix_ms(3, 14, 12, 0, 0), config_key='"Harbour Cafe Guest"NONE',
             bssid="02:00:5e:20:00:01", latitude=0.3141, longitude=0.5926, location_id=1, network_id=0),
        dict(time=unix_ms(3, 15, 19, 0, 0), time_major=unix_ms(3, 15, 19, 0, 0), config_key='"Velloway Home"WPA_PSK',
             bssid="02:00:5e:20:00:02", latitude=-1.0, longitude=-1.0, latitude_major=0.2718, longitude_major=0.8281,
             location_id=2, network_id=1),
        dict(time=unix_ms(3, 16, 9, 0, 0), time_major=None, config_key='"Office-5G"WPA_EAP', bssid="02:00:5e:20:00:03",
             location_id=3, network_id=2),
    ]
    return [
        sqlite_fixture(PKG, "data/system/WifiConfigStore.db", WIFI_CONFIGS_SCHEMA, {"configs": configs}),
        sqlite_fixture(PKG, "data/system/wifigeofence.db", WIFI_GEOFENCE_SCHEMA, {"geofence_wifi": geo}),
    ]


LOCKSETTINGS_SCHEMA = """
CREATE TABLE android_metadata (locale TEXT);
CREATE TABLE locksettings (_id INTEGER PRIMARY KEY AUTOINCREMENT, name TEXT, user INTEGER, value TEXT);
"""


def lock_settings() -> list:
    rows = [
        dict(name="lockscreen.password_type", user=0, value="131072"),
        dict(name="sp-handle-ts", user=0, value=str(unix_ms(1, 2, 8, 5, 0))),
        dict(name="lockscreen.disabled", user=0, value="0"),
        dict(name="lock_screen_owner_info_enabled", user=0, value="0"),
        dict(name="migrated_frp2", user=0, value="true"),
    ]
    return [sqlite_fixture(PKG, "data/system/locksettings.db", LOCKSETTINGS_SCHEMA, {"locksettings": rows})]


APP_OP_HISTORY_SCHEMA = """
CREATE TABLE app_op_accesses(id INTEGER PRIMARY KEY,uid INTEGER,package_name TEXT,device_id TEXT,op_code INTEGER,
  attribution_tag TEXT,uid_state INTEGER,op_flags INTEGER,attribution_flags INTEGER,chain_id INTEGER,access_time INTEGER,
  access_duration INTEGER,total_duration INTEGER,access_count INTEGER,reject_count INTEGER);
"""


def app_op_history() -> list:
    """Android 16 app op history (data/system/appops/app_op_history_{long,short}_interval.db)."""
    def row(i, uid, pkg, op, state, flags, t, dur, total, count, reject, tag=None, chain=-1, aflags=0):
        return dict(id=i, uid=uid, package_name=pkg, device_id=None, op_code=op, attribution_tag=tag, uid_state=state,
                    op_flags=flags, attribution_flags=aflags, chain_id=chain, access_time=t, access_duration=dur,
                    total_duration=total, access_count=count, reject_count=reject)
    long_rows = [
        row(1, 10123, "com.example.chat", 26, 200, 1, unix_ms(3, 2, 9, 1, 0), 45_000, 45_000, 1, 0),
        row(2, 10123, "com.example.chat", 27, 200, 1, unix_ms(3, 2, 9, 1, 5), 40_000, 40_000, 1, 0, tag="voice_note"),
        row(3, 10200, "com.example.maps", 1, 600, 8, unix_ms(3, 2, 14, 30, 0), -1, 0, 3, 1, chain=7, aflags=4),
        row(4, 10200, "com.example.maps", 166, 500, 1, unix_ms(3, 2, 14, 31, 0), -1, 0, 1, 0),
        row(5, 10300, "com.example.tracker", 999, 700, 16, unix_ms(3, 3, 6, 0, 0), -1, 0, 0, 2),
    ]
    short_rows = [
        row(1, 10123, "com.example.chat", 26, 200, 1, unix_ms(3, 4, 18, 0, 0), 12_000, 12_000, 1, 0),
    ]
    return [
        sqlite_fixture(PKG, "data/system/appops/app_op_history_long_interval.db", APP_OP_HISTORY_SCHEMA,
                       {"app_op_accesses": long_rows}),
        sqlite_fixture(PKG, "data/system/appops/app_op_history_short_interval.db", APP_OP_HISTORY_SCHEMA,
                       {"app_op_accesses": short_rows}),
    ]


def main() -> None:
    report(accounts() + samsung_wifi() + lock_settings() + app_op_history() + [
        text_fixture(PKG, "data/system/packages.xml", packages_xml()),
        text_fixture(PKG, "data/system/users/0.xml", user_xml()),
        text_fixture(PKG, "data/system/install_sessions.xml", install_sessions_xml()),
        text_fixture(PKG, "data/misc/adb/adb_temp_keys.xml", adb_keys_xml()),
    ])


if __name__ == "__main__":
    main()
