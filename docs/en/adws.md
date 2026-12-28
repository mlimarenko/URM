[Docs](README.md) · [Русский](../ru/adws.md)

# ADWS and directory writes

`directory.ldap` uses LDAP for directory reads and most writes. Managed creation
of AD users, groups and organizational units uses Windows ADWS, not LDAP Add.
Membership is owned by the access lifecycle, not ADWS.

## Windows AD offboarding

Open `ad-offboarding` in Processes or start it from the person or account
card. Select the person, account and source. URM verifies that they belong
together before you confirm. After confirmation it plans the account disable;
if validation or planning fails, no grants are revoked.

After successful planning, URM revokes **all managed grants for this person
across all sources** but disables only the selected AD account.
It does not archive the person, change mailboxes or remove unmanaged memberships.
If a step fails, check grant history and account state. Earlier changes are not
automatically reversed.

The source requires `allow_writes` and `allow_observed_writes`. The operator needs
`runs.start`, `people.read`, `people.manage`, `access.manage` and `sources.manage`.
Also authorize revocation of each grant and `disable_observed` on the selected
account with the `enabled` attribute. External writers can still change the
account between the version check and the write.

## ADWS setup

Configure the LDAP source with `adws_host`, the canonical DNS name of the domain
controller, and `adws_username`, the Kerberos client principal. `adws_service`
defaults to `host`; the SPN is `<adws_service>/<adws_host>`. `adws_port` defaults
to 9389. Optional `adws_connect_host` and `adws_connect_port` change the socket
destination for forwarding, not the endpoint URI, SPN or Kerberos identity.
The Windows Integrated endpoint is
`net.tcp://<adws_host>:<adws_port>/ActiveDirectoryWebServices/Windows/ResourceFactory`.

Configure KDC discovery in the worker environment using external `KRB5_CONFIG`
when needed; the plugin does not configure a KDC. The bind password comes from
the source's `bind_password_ref`. The runtime image includes the Kerberos
bindings; mutual authentication, integrity and confidentiality are required.
NTLM and ambient credentials are not accepted.

The bind identity must be able to read the parent container and its
`objectGUID`, and have the necessary directory permissions. Resource permissions,
scope grants and source write settings also apply. For AD user creation,
`user_create_enabled` must be explicit: `true` requires an initial password;
`false` creates a disabled user and permits omitting it. The initial password is
a separate secret reference, not the bind password.

Create sends one ADWS request and accepts only the correlated response with a
GUID identity. Missing endpoint configuration or failed preflight prevents the
effect. A lost or invalid response after sending can yield `effect_unknown`;
inspect the directory before taking further action, rather than blindly retrying.
The codec bounds messages to 1 MiB, 20,000 records, depth 128 and strings of
64 KiB; unknown or malformed records are rejected.

The transport uses the `application/negotiate` preamble, an MS-NNS handshake
with a five-byte header and sealed frames with a four-byte little-endian length.
The handshake is limited to eight steps and 64 KiB per token; frames are limited
to 4 MiB and the socket timeout is 15 seconds. Payloads must be sealed.
Create uses SOAP 1.2, WS-Transfer `Create` and MS-WSTIM `AddRequest`; the
`CreateResponse` must relate to the request `MessageID` and contain
`ResourceCreated/ad:objectReferenceProperty` in GUID form. There is no LDAP
fallback after an uncertain result.

The local codec reads `MultiByteInt31` as up to five little-endian seven-bit
groups, bounded by `0x7FFFFFFF`. Its MC-NBFSE string table is scoped to one
message: session dictionary IDs are odd and static IDs even. Unknown dictionary
IDs, comments, arrays, unbalanced elements, trailing or truncated bytes and
foreign envelopes fail closed. The encoder uses literal names and attributes;
it does not mutate a process-wide dictionary.

## Write guarantees

AD profile updates use observed preconditions: the current identity and values
are checked, but this is not an atomic compare-and-swap against external writers.
AD state, password, rename, move and delete use explicitly observed operations
and require `allow_observed_writes` on the source. They read the immutable
identity and exact version before the effect and read back afterward. The plan
reports `external_writer_race`: another writer can change the object between
check and effect. This is not `backend_atomic`.

OpenLDAP membership writes are off by default. Enabling them requires
`openldap_transactional_memberships: true`, `allow_writes: true`, explicit
non-empty `user_parent_dn` and `group_parent_dn`, and `ldaps` or `starttls`.
The server must support RFC 5805 transactions and assertions and run the
`memberOf` overlay. Each write asserts immutable `entryUUID` and `entryCSN`,
commits one transaction that includes an empty asserted `Modify` with
intentional operational metadata changes, and succeeds only after readback of
the same identities and memberships. Only `groupOfNames` and dual `posixGroup` +
`extensibleObject` groups with verified `member`/`memberUid` mirrors are
eligible; pure POSIX, mixed, unknown and mismatched groups return `unsupported`,
which is a refusal, not a no-op success. Primary GID (`gidNumber`) is never
removed or changed, and existing observed membership requires explicit adoption.
In this mode, a new `groupOfNames` under `group_parent_dn` uses
`cn=empty-membership-placeholder` instead of granting access to a person.
Deletion of `groupOfNames` groups is unsupported and is
not advertised: the empty-group guard conflicts with the schema's required
`member` attribute. The guard is not relaxed to permit deletion.
OpenLDAP state operations require the target's `pwdPolicySubentry` and a readable
policy with `pwdLockout=TRUE`; otherwise state is unavailable and the operations
are unsupported.

Directory writes require the corresponding source configuration and external
permissions. An advertised descriptor alone does not prove a particular source
or operation is usable.
