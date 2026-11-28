"""Seed fixtures for com.android.permission: runtime-permissions.xml and roles.xml (text XML, Android 11 layout).

Element names per AOSP RuntimePermissionsPersistence / RolesPersistence. All values synthetic.
"""

from _common import report, text_fixture

PKG = "com.android.permission"
BASE = "data/misc_de/0/apexdata/com.android.permission"

RUNTIME = """<?xml version='1.0' encoding='UTF-8' standalone='yes' ?>
<runtime-permissions version="8" fingerprint="example/testdevice/testdevice:11/RQ0A.260101.001/1:user/release-keys">
  <pkg name="com.example.chat">
    <item name="android.permission.CAMERA" granted="true" flags="301" />
    <item name="android.permission.READ_CONTACTS" granted="true" flags="301" />
    <item name="android.permission.ACCESS_FINE_LOCATION" granted="false" flags="300" />
  </pkg>
  <pkg name="com.example.mail">
    <item name="android.permission.POST_NOTIFICATIONS" granted="true" flags="0" />
  </pkg>
  <pkg name="org.example.sideload">
    <item name="android.permission.READ_SMS" granted="true" flags="1" />
    <item name="android.permission.RECORD_AUDIO" granted="true" flags="1" />
  </pkg>
  <shared-user name="android.uid.example">
    <item name="android.permission.READ_PHONE_STATE" granted="true" flags="20" />
  </shared-user>
</runtime-permissions>
"""

ROLES = """<?xml version='1.0' encoding='UTF-8' standalone='yes' ?>
<roles version="1" packagesHash="0A1B2C3D4E5F">
  <role name="android.app.role.SMS">
    <holder name="com.example.messages" />
  </role>
  <role name="android.app.role.DIALER">
    <holder name="com.example.dialer" />
  </role>
  <role name="android.app.role.BROWSER">
    <holder name="org.example.browser" />
  </role>
  <role name="android.app.role.HOME">
    <holder name="com.example.launcher" />
  </role>
</roles>
"""


def main() -> None:
    report([
        text_fixture(PKG, f"{BASE}/runtime-permissions.xml", RUNTIME),
        text_fixture(PKG, f"{BASE}/roles.xml", ROLES),
    ])


if __name__ == "__main__":
    main()
