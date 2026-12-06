# Provisioning with SCIM

Baseline speaks SCIM 2.0 (RFC 7643 and RFC 7644), so your identity provider can add people to a
site, keep their names, emails and groups up to date, and turn them off when they leave. It
works with Microsoft Entra ID, Okta, Google Workspace and anything else that provisions over
SCIM 2.0.

Provisioning belongs to a single sign-on provider, so set that up first (**Settings › Single
sign-on**, T12). People still sign in through single sign-on; SCIM only decides who has an
account and which groups they are in.

## What it does

| The provider sends | Baseline does |
|---|---|
| A new user | Adds the person, with `userName` (or the primary email) as their email and `name` as their name. If someone already has that email, they are linked instead of added twice. |
| A change to a user | Changes the person's name and email. |
| `active: false` | Turns the person's account off and ends every session they have open. |
| `DELETE` a user | The same as `active: false`. Nobody is ever deleted: their content, history and audit trail stay. Provisioning them again turns them back on. |
| A group, and its members | Keeps the group. Its display name is matched against **Role mapping** (People › Role mapping, P12) for this provider; a match gives the role, on this site only. A group no rule names is kept and gives nothing. |
| A member leaves a group | Takes away the role that group gave, if "Take roles away when someone leaves a group" is on in Role mapping. |

Roles given by hand on a person's page are never touched. Roles from provisioning show on the
person's page as coming from single sign-on, like those from signing in.

**People who work on more than one site.** Each site has its own token, and a token only ever
sees the users and groups provisioned on its own site. If a person also has a role on another
site (or is an install administrator, or is the only person with emergency access), turning them
off from this site takes away what this site's provisioning gave them and ends their sessions,
but leaves their account on; their name and email are left as they are too.

**Audit.** Every change is logged as the provider's own agent, named after it ("Town staff
accounts provisioning", under People › Agents). Pause that agent to stop provisioning at once.
The single sign-on page shows when the provider last synced, its last change, and its five most
recent errors.

## Make a token

1. Go to **Settings › Single sign-on** and choose **Edit** on the provider.
2. Under **Provisioning (SCIM)**, copy the **Endpoint address**. It ends in `/scim/v2`.
3. Choose **Make a token**. Copy it now: it is shown once, and only its last four characters
   are kept. **Make a new token** asks first, because the one in use stops working at once.

The line under the heading says how provisioning is doing: **Working**, **N errors today**,
**Not set up** (no token), or **Paused** (its agent is paused; the link goes to it).

**Stop provisioning** cancels the token. People already added, and their groups, stay; make a
new token to start again.

On an install with more than one site, do this on each site you want provisioned, from that
site's own address: the endpoint address and the token are that site's.

## Microsoft Entra ID

1. In the Entra admin center, open **Enterprise applications** and the application you made
   for Baseline's single sign-on.
2. Open **Provisioning**, choose **Get started** (or **New configuration**) and set
   **Provisioning Mode** to **Automatic**.
3. Under **Admin Credentials**:
   - **Tenant URL**: the endpoint address from Baseline.
   - **Secret Token**: the token from Baseline.
   Choose **Test Connection**. It should say the credentials are authorized.
4. Under **Mappings**, keep **Provision Microsoft Entra ID Users** and **Provision Microsoft
   Entra ID Groups** on. In the user mapping, `userName` should be the user principal name or
   mail, and `emails[type eq "work"].value` the mail. Baseline needs one of them to be an
   email address.
5. Under **Settings**, set **Scope** to "Sync only assigned users and groups", then assign the
   people and groups under **Users and groups**.
6. Set **Provisioning Status** to **On** and save. Entra syncs within about 40 minutes, then
   every 40 minutes.
7. In Baseline, open **People › Role mapping** for the provider and add a rule for each group
   (by its display name in Entra) that should give a role here.

Entra's quirks are handled for you: booleans sent as `"True"` and `"False"`, capitalised
operations (`Replace`, `Add`), members removed with the member in `value`, and the
`emails[type eq "work"].value` and enterprise extension paths.

## Okta

1. In the Okta admin console, open the app integration you use for Baseline's single sign-on
   (or add one from **Applications › Create App Integration**, OIDC, with SCIM provisioning).
2. On **General**, under **App Settings**, choose **Edit**, set **Provisioning** to **SCIM** and
   save.
3. On the new **Provisioning** tab, choose **Edit** under **SCIM Connection**:
   - **SCIM connector base URL**: the endpoint address from Baseline.
   - **Unique identifier field for users**: `userName`.
   - **Supported provisioning actions**: Push New Users, Push Profile Updates, Push Groups.
   - **Authentication Mode**: HTTP Header, and paste the token from Baseline as the Bearer
     token.
   Choose **Test Connector Configuration**, then **Save**.
4. Under **Provisioning › To App**, turn on **Create Users**, **Update User Attributes** and
   **Deactivate Users**.
5. Assign people (and groups) on the **Assignments** tab. To send groups, add them on the
   **Push Groups** tab.
6. In Baseline, add a Role mapping rule for each pushed group that should give a role here.

Okta's usual shapes are handled too: `replace` with a value object and no path (how it
deactivates), full-profile `PUT`, and `members[value eq "…"]` removals.

## Google Workspace

Google Workspace provisions only to apps in its own catalog, not to apps you add yourself, so it
cannot provision Baseline directly. Use a provider in between (Entra ID or Okta, federated with
Google), or add people in Baseline by hand.

## What Baseline answers

| | |
|---|---|
| `GET /scim/v2/ServiceProviderConfig`, `/ResourceTypes`, `/Schemas` | What is supported. No token needed. |
| `GET /scim/v2/Users` | `filter` with `userName eq`, `externalId eq`, `id eq` or `emails eq`; `startIndex` and `count` (at most 200). |
| `POST`, `GET`, `PUT`, `PATCH`, `DELETE /scim/v2/Users/{id}` | As above. |
| `GET /scim/v2/Groups` | `filter` with `displayName eq`, `externalId eq` or `id eq`; `excludedAttributes=members`. |
| `POST`, `GET`, `PUT`, `PATCH`, `DELETE /scim/v2/Groups/{id}` | `PATCH` answers 204. |

Not supported: bulk, sorting, ETags, password changes, and filters other than `eq`. Errors
come in the SCIM error schema, with `scimType` where one applies (`uniqueness` for a userName or
group name already used here, `invalidFilter`, `invalidValue`, `invalidSyntax`, `invalidPath`).
Group members must be users provisioned on the same site; any other id is refused with
`invalidValue`.

Each user has its own SCIM id, separate from the person's id in Baseline, so the same person
provisioned on two sites has two unrelated ids.

## The API

The single sign-on page is built on two endpoints, for scripts:

- `GET /api/v1/auth/providers/{id}/scim`: the endpoint address, the token's last four
  characters, the last sync and change, and recent errors (MCP tool
  `auth.providers.scim.get`).
- `POST /api/v1/auth/providers/{id}/scim/token`: a new token, shown once. People only: an agent
  cannot make one (`auth.providers.scim.token` refuses agents).
- `POST /api/v1/auth/providers/{id}/scim/stop`: stops provisioning (the token stops working).
  People only (`auth.providers.scim.stop`).

`/scim/v2` itself is a protocol endpoint, like `/mcp` and `/oauth`, so it has no MCP tools.
