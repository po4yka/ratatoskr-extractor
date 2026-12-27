-- Current extractor-owned PostgreSQL schema. Development has no migration history: a schema
-- change edits this file and test databases are created from it.

create schema extractor;

create table extractor.sources (
    source_id       uuid        primary key,
    owner_id        uuid        not null,
    original_url    text        not null,
    normalized_url  text        not null,
    canonical_url   text        not null,
    host             text        not null,
    classification   text        not null,
    created_at       timestamptz not null,
    source_kind      text        not null default 'url',
    blob_digest_hex  text,
    constraint sources_kind_is_known check (source_kind in ('url', 'blob')),
    constraint sources_blob_columns_match_kind check ((source_kind = 'blob') = (blob_digest_hex is not null)),
    constraint sources_blob_digest_is_sha256 check (blob_digest_hex is null or blob_digest_hex ~ '^[0-9a-f]{64}$'),
    constraint sources_urls_are_bounded check (length(original_url) between 1 and 8192 and length(normalized_url) between 1 and 8192 and length(canonical_url) between 1 and 8192),
    constraint sources_host_is_bounded check (length(host) between 1 and 253),
    unique (owner_id, normalized_url)
);

create table extractor.extraction_runs (
    run_id              uuid        primary key,
    command_id          uuid        not null unique,
    operation_id        uuid        not null,
    owner_id            uuid        not null,
    correlation_id      text        not null,
    -- The service that sent the command. It decides whether the operation goes on after the run.
    producer            text        not null,
    source_id           uuid        not null references extractor.sources (source_id),
    status              text        not null,
    policy_version      text        not null,
    normalizer_version  text        not null,
    parser_version      text        not null,
    queued_at           timestamptz not null,
    started_at          timestamptz,
    completed_at        timestamptz,
    last_error_class    text,
    claimed_until       timestamptz,
    claimed_by          text,
    -- The blob claim of the command that queued this run (owner, media type, length), verified
    -- against the stored bytes. It belongs to the run, not to the shared source row, so two
    -- captures of one digest are each judged against their own claim. A url run carries none.
    blob_owner          text,
    blob_media_type     text,
    blob_length_bytes   bigint,
    -- The document of a run that succeeded. A deletion finds the runs of a document by it.
    document_id         uuid,
    constraint extraction_run_document_has_success check (document_id is null or status = 'succeeded'),
    constraint extraction_run_producer_is_bounded check (length(producer) between 1 and 64),
    constraint extraction_run_status_is_known check (status in ('queued', 'running', 'succeeded', 'failed', 'cancelled')),
    constraint extraction_run_times_match_status check ((status = 'cancelled' or (started_at is not null) = (status in ('running', 'succeeded', 'failed'))) and (completed_at is not null) = (status in ('succeeded', 'failed', 'cancelled'))),
    constraint extraction_run_error_is_safe check (last_error_class is null or length(last_error_class) between 1 and 64),
    constraint extraction_run_claim_is_whole check ((claimed_until is null) = (claimed_by is null)),
    constraint extraction_run_claimed_by_is_bounded check (claimed_by is null or length(claimed_by) between 1 and 64),
    constraint extraction_run_blob_claim_is_whole check ((blob_owner is null) = (blob_media_type is null) and (blob_owner is null) = (blob_length_bytes is null)),
    constraint extraction_run_blob_owner_is_bounded check (blob_owner is null or length(blob_owner) between 1 and 64),
    constraint extraction_run_blob_length_is_non_negative check (blob_length_bytes is null or blob_length_bytes >= 0)
);

create index extraction_runs_queued_idx on extractor.extraction_runs (queued_at) where status in ('queued', 'running');

create index extraction_runs_operation_idx on extractor.extraction_runs (operation_id);

create index extraction_runs_document_idx on extractor.extraction_runs (owner_id, document_id)
    where document_id is not null;

-- No reference to a run: a cancel can arrive before the capture command of its operation, and most
-- cancels are for operations of other services.
create table extractor.operation_cancels (
    operation_id  uuid        not null,
    owner_id      uuid        not null,
    received_at   timestamptz not null,
    primary key (operation_id, owner_id)
);

comment on table extractor.operation_cancels is 'Requested cancels of the last eight days, also of operations that this service does not run.';

create table extractor.fetches (
    fetch_id             uuid        primary key,
    run_id               uuid        not null references extractor.extraction_runs (run_id),
    final_url            text        not null,
    http_status          integer     not null,
    media_type           text        not null,
    declared_charset     text,
    wire_bytes           bigint      not null,
    decoded_bytes        bigint      not null,
    attempts             integer     not null,
    cache_outcome        text        not null,
    etag                 text,
    last_modified        text,
    fetched_at           timestamptz not null,
    constraint fetch_status_is_http check (http_status between 100 and 599),
    constraint fetch_sizes_are_non_negative check (wire_bytes >= 0 and decoded_bytes >= 0),
    constraint fetch_attempts_are_positive check (attempts > 0),
    constraint fetch_cache_outcome_is_known check (cache_outcome in ('fresh', 'revalidated'))
);

create table extractor.artifacts (
    artifact_id      uuid        primary key,
    run_id           uuid        not null references extractor.extraction_runs (run_id),
    kind             text        not null,
    owner_service    text        not null,
    digest_algorithm text        not null,
    digest_hex       text        not null,
    media_type       text        not null,
    length_bytes     bigint      not null,
    created_at       timestamptz not null,
    constraint artifact_kind_is_known check (kind in ('raw_source', 'document_ir', 'diagnostics', 'archived_media')),
    constraint artifact_is_extractor_owned check (owner_service = 'ratatoskr-extractor'),
    constraint artifact_digest_is_sha256 check (digest_algorithm = 'sha256' and digest_hex ~ '^[0-9a-f]{64}$'),
    constraint artifact_length_is_non_negative check (length_bytes >= 0)
);

create table extractor.media_archives (
    media_id      uuid        primary key,
    run_id        uuid        not null references extractor.extraction_runs (run_id),
    video_id      text        not null,
    digest_hex    text        not null,
    media_type    text        not null,
    length_bytes  bigint      not null,
    created_at    timestamptz not null,
    expires_at    timestamptz not null,
    constraint media_archives_video_id_is_bounded check (length(video_id) between 1 and 32),
    constraint media_archives_digest_is_sha256 check (digest_hex ~ '^[0-9a-f]{64}$'),
    constraint media_archives_length_is_positive check (length_bytes > 0),
    constraint media_archives_expiry_follows_creation check (expires_at > created_at)
);

create index media_archives_expiry_idx on extractor.media_archives (expires_at);

create table extractor.candidates (
    candidate_id      uuid        primary key,
    run_id            uuid        not null references extractor.extraction_runs (run_id),
    strategy          text        not null,
    extractor_version text        not null,
    metrics           jsonb       not null,
    score             double precision,
    reasons           jsonb       not null,
    selected          boolean     not null,
    artifact_id       uuid        references extractor.artifacts (artifact_id),
    created_at        timestamptz not null,
    constraint candidate_strategy_is_bounded check (length(strategy) between 1 and 64),
    constraint candidate_metrics_are_object check (jsonb_typeof(metrics) = 'object'),
    constraint candidate_reasons_are_array check (jsonb_typeof(reasons) = 'array'),
    constraint candidate_score_is_unit_interval check (score is null or score between 0.0 and 1.0),
    unique (run_id, strategy, extractor_version)
);

create unique index candidates_one_selected_per_run_idx on extractor.candidates (run_id) where selected;

create table extractor.provider_resolutions (
    step_id        uuid        primary key,
    run_id         uuid        not null references extractor.extraction_runs (run_id),
    ordinal        integer     not null,
    kind           text        not null,
    outcome        text,
    failure_class  text,
    resolved_url   text,
    created_at     timestamptz not null default now(),
    constraint provider_resolution_kind_is_known check (kind in ('provider_attempt', 'resolved_target', 'html_fallback', 'render_policy'))
);

-- The outbox and the inbox belong to the crate ratatoskr-service-runtime, which reads, writes and
-- deletes their rows. A test compares them with its definition. No other table may refer to them.
create table extractor.outbox (
    message_id       uuid        primary key,
    position         bigint      generated always as identity,
    subject          text        not null,
    payload          jsonb       not null,
    enqueued_at      timestamptz not null default clock_timestamp(),
    attempt_count    integer     not null default 0,
    next_attempt_at  timestamptz not null default clock_timestamp(),
    claimed_by       uuid,
    claimed_until    timestamptz,
    published_at     timestamptz,
    stream_sequence  bigint,
    last_error       text,
    undeliverable_at timestamptz,

    constraint outbox_subject_is_a_message_subject
        check (subject ~ '^(cmd|evt)(\.[a-z][a-z0-9_-]*){2,}\.v[1-9][0-9]*$'),
    constraint outbox_subject_is_known
        check (subject in ('evt.content.document.extracted.v1', 'evt.platform.operation.reported.v1')),
    constraint outbox_payload_is_an_object
        check (jsonb_typeof(payload) = 'object'),
    constraint outbox_attempt_count_is_not_negative
        check (attempt_count >= 0),
    constraint outbox_claim_is_whole
        check ((claimed_by is null) = (claimed_until is null)),
    constraint outbox_last_error_is_a_class
        check (last_error ~ '^[a-z][a-z0-9_]{0,63}$'),
    constraint outbox_has_one_final_state
        check (published_at is null or undeliverable_at is null)
);

create index outbox_unpublished_idx on extractor.outbox (position)
    where published_at is null and undeliverable_at is null;

create table extractor.inbox (
    consumer    text        not null,
    message_id  uuid        not null,
    subject     text        not null,
    outcome     text        not null,
    consumed_at timestamptz not null default clock_timestamp(),

    constraint inbox_message_is_consumed_once
        primary key (consumer, message_id),
    constraint inbox_outcome_is_known
        check (outcome in ('applied', 'skipped', 'rejected'))
);

-- No reference to a source: the source is gone.
create table extractor.removed_addresses (
    owner_id       uuid        not null,
    address_digest bytea       not null,
    removed_at     timestamptz not null,
    primary key (owner_id, address_digest),
    constraint removed_addresses_digest_is_sha256 check (length(address_digest) = 32)
);

comment on table extractor.removed_addresses is 'SHA-256 of the normalized addresses whose documents an owner deleted. No automatic capture reads them again.';

create table extractor.blob_erasure_queue (
    digest_hex  text        primary key,
    queued_at   timestamptz not null default transaction_timestamp(),
    constraint blob_erasure_queue_digest_is_sha256 check (digest_hex ~ '^[0-9a-f]{64}$')
);

comment on table extractor.blob_erasure_queue is 'Stored bytes that lost a row. A digest leaves the queue when its file is gone, and that waits for the last row that names it.';

create table extractor.render_budgets (
    utc_day    date    primary key,
    escalated  integer not null,
    constraint render_budgets_count_is_non_negative check (escalated >= 0)
);

comment on table extractor.render_budgets is 'Per-UTC-day count of published render commands; the escalation budget ceiling reads it atomically.';

comment on schema extractor is 'State owned exclusively by ratatoskr-extractor.';
comment on table extractor.artifacts is 'BlobRef fields only; raw artifact bytes never enter PostgreSQL.';
comment on table extractor.media_archives is 'Retention-bounded media archive accounting; BlobRef facts live in artifacts.';
comment on table extractor.candidates is 'Persistence shape for plan item 5; item 6 does not generate scores.';
