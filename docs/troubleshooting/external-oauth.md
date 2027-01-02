# External MCP OAuth diagnostics

Start the existing collector with `RUST_LOG=info,hennery_sessions=debug`.
For a combined collector and local host, use:

```sh
RUST_LOG=info,hennery_sessions=debug hennery up
```

Keep the normal data directory and public URL options. Do not start a second
collector on the same data directory. Service installations must pass the
variable to the service process, rather than only to an interactive shell.

Search collector logs for `external OAuth`. Token issuance records include the
grant ID, grant type, access-token lifetime, grant expiry and whether a refresh
token was issued. No token values, authorization codes or secrets are logged.

Record the time of authorization and the first failed tool call before
reconnecting. Correlate issuance and rejection records by grant ID when present:

- `refresh_issued=false`: no refresh token was issued; check `offline_access`.
- `refresh_token_reuse`: an old refresh token was presented and the grant was revoked.
- `authorization_code_reuse`: a consumed authorization code was presented and the grant was revoked.
- `refresh_token_not_found`: the refresh credential did not match this client/resource.
- `grant_expired_or_inactive`: the grant expired or is no longer active.
- `scope_mismatch`: refresh requested a different set of scopes.

The token endpoint also logs fixed OAuth error categories. A generic
`invalid_grant` alone does not establish token reuse. These records do not cover
all admission failures (for example malformed form data or rate limiting), and
absence of a refresh record alone does not prove a client defect.

## Refresh a saved tool list

If `hennery_capabilities` works but no `work_*` tools appear, compare its
`client_id` with the connection ID in **Settings → Connected apps → Work
projects**. Check the existing read grant on that connection and the intended
hat and project. A broad session grant does not imply project access.

Older collectors including v0.25.0 omitted all Work definitions before the
first read grant. An app can keep that snapshot across turns and OAuth token
refreshes. For a [direct custom ChatGPT MCP connection](https://developers.openai.com/plugins/deploy/connect-chatgpt),
open the connection under **Plugins**, select **Refresh**, inspect the tool
list and start a new conversation. For a [managed workspace](https://help.openai.com/en/articles/12584461-connecting-custom-mcp-servers-in-chatgpt)
the app manager may need to review new tools. Do not disconnect the app or
expand permissions to refresh metadata.

After a client loads the stable catalogue, consent changes only need a fresh
`work_capabilities({})` call. With no live project read grant it returns
`not_found`. With a grant, check the exact returned project and its
`permissions` before using any command. The collector rechecks access even
when a cached definition or a previous receipt is available. The external
endpoint does not advertise tool-list change notifications. Its session
events and Work change feed do not update a client's catalogue.
