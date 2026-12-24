import { createContext, useContext } from 'react';
import type { ApiError, Kind, Op, Tls } from './api';

export type Lang = 'en' | 'tr';

export const mac = /Mac|iPhone|iPad/.test(navigator.platform);
export const mod = (key: string) => (mac ? '⌘' : 'Ctrl+') + key;
export const findKey = mod('K');
export const detailsKey = mod('I');
export const runKey = mod(mac ? '↩' : 'Enter');

const enNum = new Intl.NumberFormat('en');
const trNum = new Intl.NumberFormat('tr');
const rowsEn = (n: number) => `${enNum.format(n)} ${n === 1 ? 'row' : 'rows'}`;
const rowsTr = (n: number) => `${trNum.format(n)} satır`;
const changesEn = (n: number) => `${enNum.format(n)} ${n === 1 ? 'change' : 'changes'}`;
const changesTr = (n: number) => `${trNum.format(n)} değişiklik`;
const daysLeft = (iso: string) => Math.max(1, Math.round((new Date(iso).getTime() - Date.now()) / 864e5));
const short = (sql: string) => {
  const s = sql.replace(/\s+/g, ' ').trim();
  return s.length > 60 ? s.slice(0, 60) + '…' : s;
};

const en = {
  locale: 'en',
  num: (n: number) => enNum.format(n),
  rows: rowsEn,
  aboutRows: (n: number) => `~${rowsEn(n)}`,

  host: 'Host', port: 'Port', user: 'User', password: 'Password', database: 'Database', optional: 'Optional',
  connect: 'Connect', connecting: 'Connecting…', connected: 'Connected', signedIn: 'Signed in', disconnect: 'Disconnect', signIn: 'Sign in', signingIn: 'Signing in…', signOut: 'Sign out',
  signInNote: 'The password of this WhoopSQL, not of the database.', hostLocked: 'Whoever set up WhoopSQL allowed only this server.',
  encryption: 'Encryption',
  tls: { off: 'Off', preferred: 'Use if available', required: 'Required', verify: 'Required, and check the certificate' } as Record<Tls, string>,
  tlsShort: { off: 'Off', preferred: 'If available', required: 'Required', verify: 'Checked' } as Record<Tls, string>,
  tlsFixed: 'Set by whoever installed WhoopSQL',
  tlsUnavailableFixed: 'This server does not offer encryption, and this WhoopSQL requires it. Turn on TLS on the server.',
  tlsFailed: 'An encrypted connection to the server could not be made. Its TLS version or certificate may be too old.',
  encrypted: 'The connection is encrypted', notEncrypted: 'The connection is not encrypted', notEncryptedShort: 'no TLS',
  passwordNote: 'The password stays in memory and is never saved.',

  tables: 'Tables', language: 'Language', theme: 'Theme',
  themeAuto: 'System', themeLight: 'Light', themeDark: 'Dark',
  noTables: 'This database has no tables.',
  retry: 'Try again', close: 'Close',
  rowsTab: 'Rows', structureTab: 'Structure', openInQuery: 'Open in Query',
  emptyTable: 'This table is empty.',
  notPageable: (n: number) => `There is no primary key to page by. Showing the first ${rowsEn(n)}.`,
  colName: 'Column', colType: 'Type', colNull: 'Allows NULL', colDefault: 'Default', colExtra: 'Extra',
  yes: 'Yes', no: 'No', indexes: 'Indexes', unique: 'unique',
  cellCut: (bytes: number) => `This is only the start of the value. The full value is ${enNum.format(bytes)} bytes.`,
  binary: (bytes: number) => `Binary value, ${enNum.format(bytes)} bytes, shown as hex.`,

  run: 'Run', stop: 'Stop', stopping: 'Stopping…', checking: 'Checking…', running: 'Running…', ran: 'Finished',
  editorLabel: 'SQL editor', editorHint: 'Write SQL here',
  results: 'Results', noRows: 'No rows matched.',
  took: (rows: number, ms: number) => `${rowsEn(rows)} in ${enNum.format(ms)} ms`,
  truncated: 'There are more rows. Only the first 500 are shown.',
  notRun: 'Not run', failed: 'Failed', failedUnknown: 'Outcome unknown', done: 'Done',
  waiting: 'Waiting for your answer',
  undoRefused: 'Not undone. The database server refused it.',
  undoLocked: 'Not undone. Someone else is using these rows right now. Try again in a moment.',
  undoDenied: 'Not undone. Your database user lacks a permission that this needs.',
  undoBroken: 'Not undone. WhoopSQL ran into an unexpected problem.',
  leftFilter: 'This row no longer matches the filter.', leftPage: 'This row is no longer on this page.',
  outcomeUnknown: 'The connection dropped while this was running, so it may or may not have finished. Check the data before you run it again.',

  ask: (kind: Kind, table: string, rows: number | undefined, exact: boolean) => {
    const n = rows === undefined ? 'rows' : exact ? rowsEn(rows) : `about ${rowsEn(rows)}`;
    if (kind === 'delete') return `Delete ${n} from ${table}?`;
    if (kind === 'update') return `Update ${n} in ${table}?`;
    if (kind === 'drop_table') return `Drop table ${table}?`;
    if (kind === 'truncate') return `Empty table ${table}?`;
    return 'Run this command?';
  },
  act: (kind: Kind, table: string, rows: number | undefined, exact: boolean) => {
    const n = rows === undefined || !exact ? 'rows' : rowsEn(rows);
    if (kind === 'delete') return `Delete ${n}`;
    if (kind === 'update') return `Update ${n}`;
    if (kind === 'drop_table') return `Drop ${table}`;
    if (kind === 'truncate') return `Empty ${table}`;
    return 'Run command';
  },
  permanently: (action: string) => `${action} permanently`,
  cancel: 'Cancel',
  canUndo: 'You can undo this afterwards.',
  warnings: {
    triggers_unverified: 'Your database user cannot see whether this table has triggers. If it does, they may change other data, and undo would not bring that back.',
    foreign_keys_unverified: 'Your database user cannot see whether other tables are linked to this one. If they are, their rows may change too, and undo would not bring those back.',
    other_databases_hidden: 'This account cannot see linked tables in other databases.',
  } as Record<string, string>,
  planUsed: 'This was already sent once and may have run. It was checked again just now. Look at the data before you run it a second time.',
  databasesHidden: 'Some databases may be hidden',
  undoAnyway: 'Undo anyway', oldValues: 'Before the change', noOldValues: 'The rows were added, so there is nothing older to show.', more: 'Show more',
  cannotUndo: 'This cannot be undone.',
  noWhere: (table: string) => `There is no WHERE. This affects every row in ${table}.`,
  noneMatch: 'Nothing matches right now.',
  large: 'This is a large change. The backup needs extra disk space and time.',
  keepBackup: 'Keep a backup so I can undo',

  did: (kind: string, table: string, rows: number | null | undefined, sql: string) => {
    const n = rows == null ? 'rows' : rowsEn(rows);
    if (kind === 'edit') kind = editKind(sql);
    if (kind === 'insert') return `Added ${n} to ${table}`;
    if (kind === 'delete') return `Deleted ${n} from ${table}`;
    if (kind === 'update') return `Updated ${n} in ${table}`;
    if (kind === 'edit') return `Changed ${n} in ${table}`;
    if (kind === 'drop_table') return `Dropped table ${table}`;
    if (kind === 'truncate') return `Emptied table ${table}`;
    if (kind === 'undo') return rows ? `Restored ${n} in ${table}` : `Brought back table ${table}`;
    if (kind === 'orphan') return `Found a leftover backup of ${table}`;
    return `Ran ${short(sql)}`;
  },
  at: (what: string, time: string) => `${what} at ${time}.`,
  lastChange: 'Last change',
  undoOff: 'Undo is off on this server.',
  changesFailed: 'The last change could not be loaded.',
  undo: 'Undo', undoing: 'Undoing…', undoneNow: 'Undone',
  until: (time: string) => `Can be undone until ${time}.`,
  expired: 'Its backup has expired, so it can no longer be undone.',
  undone: (kind: string, table: string, rows: number | null | undefined) =>
    kind === 'drop_table' || kind === 'truncate' ? `Brought back table ${table}`
      : `Restored ${rows == null ? 'the rows' : rowsEn(rows)}`,
  partial: (table: string, restored: number, left: number) =>
    `Partly undone. Restored ${rowsEn(restored)} in ${table}. ${rowsEn(left)} changed later and ${left === 1 ? 'was' : 'were'} left alone.`,
  conflict: (n: number) => `Nothing was changed. ${rowsEn(n)} ${n === 1 ? 'has' : 'have'} changed since then, and undoing would overwrite that.`,
  undoOthers: (n: number) => `Undo the other ${rowsEn(n)}`,
  showConflicts: 'Show them', hideConflicts: 'Hide them',
  conflictKeys: 'Primary keys of the changed rows',
  firstKeys: (shown: number, all: number) => `First ${enNum.format(shown)} of ${enNum.format(all)}`,

  listWidth: 'Width of the table list', editorSize: 'Height of the editor',
  views: 'Views', newQuery: 'New query', queryTab: (n: number) => `Query ${n}`, closeTab: (name: string) => `Close ${name}`, openTabs: 'Open tabs',
  history: 'History', noHistory: 'No changes yet. Everything changed through WhoopSQL is recorded here.', historyOff: 'Changes are not recorded on this server.',
  pickChange: 'Select a change to read it here.', time: 'Time', actor: 'Changed by', showOriginal: 'Show the change this undid',
  undoableUntil: (time: string) => `Can be undone until ${time}`, undoableNow: 'Can be undone',
  partlyUndone: (left: number) => `Partly undone, ${rowsEn(left)} left`, undoneBy: (who: string) => `Undone by ${who}`,
  undoneAt: (who: string, time: string) => `Undone by ${who}, ${time}.`,
  backupExpired: 'Backup expired', backupDeleted: 'Backup deleted', deletedLong: 'Its backup was deleted, so it can no longer be undone.',
  notUndoable: 'Cannot be undone', pendingShort: 'Unfinished',
  pending: 'This is still running, or it was interrupted. After five minutes, connect again and its result is worked out from the backup.',
  orphan: 'A backup was found without its record, probably because the program stopped in the middle of a change. It is kept in _whoopsql and never deleted automatically.',
  tryRest: 'Try the rest again', notYours: (who: string) => `${who} made this change in another session.`, undoTheirs: (who: string) => `Undo the change by ${who}`,
  deleteBackup: 'Delete backup', deleteBackupAsk: 'After this, the change can never be undone. Its record stays in the history.',
  unrecorded: 'The command ran, but it could not be written to the history.',
  badLogin: 'The user name or password is wrong.', noServer: 'No database server answered at this address.',
  start: 'Choose a table on the left, or find one by name.', showAll: 'Show all', showLess: 'Show less', details: 'Details', pickRow: 'Select a row to read it here.',
  key: 'key', sample: (n: number, all: boolean) => (n === 1 && all ? 'The row that changes, as it is now' : `The ${all ? '' : 'first '}${n} rows that change, as they are now`),
  saved: 'Saved connections', forget: 'Remove',
  keys: 'Keyboard',
  keyWords: {
    run: 'Run the query', find: 'Find a table or command', search: 'Search in the table', filter: 'Show or hide the filter', refresh: 'Refresh', copy: 'Copy the cell', switch: 'Go to an open tab', fresh: 'New query', past: 'History', details: 'Show or hide the row panel', list: 'Show or hide the table list', stepBack: 'Take back the last unsaved change',
    undo: 'Go to Undo, then press Enter', arrows: 'Arrows', space: 'Space', move: 'Move in a table', open: 'Edit, or show the full value', save: 'Save the changes', remove: 'Delete the chosen rows', leave: 'Cancel, or leave the editor',
  },
  singleKeys: 'Use single key shortcuts',

  databases: 'Databases', commands: 'Commands', settings: 'Settings', lightTheme: 'Light theme', darkTheme: 'Dark theme',
  find: 'Find a table or command', findHint: 'Table or command', nothingFound: (text: string) => `Nothing found for “${text}”.`, startTitle: 'Nothing is open',
  findIn: (table: string) => `Search in ${table}`, filter: 'Filter', filtered: 'filtered', clearFilter: 'Clear filter', match: 'Match', and: 'and', or: 'or',
  operator: 'Operator', value: 'Value', addCond: 'Add condition', removeCond: 'Remove condition', whereHint: "total > 100 AND status = 'returned'", rawSql: 'Raw SQL', anyColumn: 'Any column', searchColumn: 'Find a column', useCond: 'Use this condition', applied: 'Applied', notApplied: 'Changed, not applied yet', applyAll: 'Apply all', clear: 'Clear', listHint: 'a, b, c',
  ops: { eq: 'is', neq: 'is not', gt: 'greater than', gte: 'at least', lt: 'less than', lte: 'at most', contains: 'contains', starts_with: 'starts with', ends_with: 'ends with', in: 'is one of', between: 'between', is_null: 'is NULL', not_null: 'is not NULL' } as Record<Op, string>,
  columns: 'Columns', sortAsc: 'Sort ascending', sortDesc: 'Sort descending', moveLeft: 'Move left', moveRight: 'Move right', hide: 'Hide column',
  count: 'Count', counting: 'Counting…', page: (n: string) => `Page ${n}`, prevPage: 'Previous page', nextPage: 'Next page', firstPage: 'First page', lastPage: 'Last page',
  goToPage: 'Go to page', go: 'Go', countRows: 'Count exactly', pageSize: 'Rows per page', fromEnd: (n: number) => (n === 1 ? 'Last' : `Last − ${enNum.format(n - 1)}`),
  noRowsText: 'The filter leaves nothing to show.', notLoaded: 'The rows could not be loaded',
  export: 'Export', exporting: 'Exporting…', exported: 'Exported', exportTable: (table: string) => `Export ${table}`, allMatching: 'All rows shown by the filter', selectedRows: (n: number) => `Selected, ${rowsEn(n)}`,
  escapeFormulas: 'Make text that looks like a formula safe for spreadsheets', copy: 'Copy', copying: 'Copying…', copied: 'Copied', copyCell: 'Copy value', copyRow: 'Copy row', copyRows: (n: number) => `Copy ${rowsEn(n)}`,
  filterBy: 'Filter by this value', follow: 'Go to the linked row', goToRow: (table: string) => `Go to ${table}`, rowsPointing: (table: string) => `Linked rows in ${table}`,
  pointsTo: 'Points to', pointedBy: 'Pointed to by', deleting: 'Deleting…',
  untilDays: (iso: string) => { const n = daysLeft(iso); return `Can be undone for ${n} more ${n === 1 ? 'day' : 'days'}`; },

  edit: 'Edit', setNull: 'Set to NULL', setEmpty: 'Set to empty text', apply: 'Apply', byDefault: 'auto', wasValue: (v: string) => `Now ${v}`,
  addRow: 'Add row', duplicate: 'Duplicate row', duplicateRows: (n: number) => `Duplicate ${rowsEn(n)}`, deleteRow: 'Delete row', deleteRows: (n: number) => `Delete ${rowsEn(n)}`,
  revertCell: 'Give up this cell', revertRow: 'Give up changes in this row', revertRows: (n: number) => `Give up changes in ${rowsEn(n)}`,
  notSaved: 'not saved', discard: 'Discard changes', discardSignOut: 'Discard and sign out', discardDisconnect: 'Discard and disconnect', discardAsk: (n: number) => `Discard ${changesEn(n)}?`, discardText: 'They have not been saved and cannot be brought back.',
  save: 'Save', saving: 'Saving…', savedWord: 'Saved', saveCount: (n: number) => `Save ${changesEn(n)}`, willSave: (n: number) => `${changesEn(n)} will be written`,
  savesTogether: 'Written in one transaction. You can undo it afterwards.',
  saveConflict: (n: number) => `Nothing was saved. ${rowsEn(n)} changed in the meantime`, saveConflictText: 'Someone else changed these rows after you read them.',
  wasRead: 'You read', isNow: 'Now', yours: 'Yours', unchanged: 'unchanged', rowGone: 'This row was deleted.', dropMine: 'Give up mine', keepMine: 'Keep mine, save again',
  pastOf: (table: string) => `Past of ${table}`, wholeHistory: 'Whole history', noPast: 'No recorded changes for this table.', now: 'Now', show: 'Show',

  mixed: 'Different values', emptyText: 'empty text', setDefault: 'Set to default', toOriginal: 'Back to the original', badJson: 'This is not valid JSON.', moreFor: (name: string) => `More for ${name}`, moreActions: 'More',
  findField: 'Find a field', noField: 'No field has this name.', pickToEdit: 'Select a row to edit it here.', panelWidth: 'Width of the row panel', writesTo: (n: number) => `What you type goes into all ${rowsEn(n)}.`,
  willBeDeleted: 'This row is about to be deleted.', keyStays: 'This identifies the row, so it cannot be changed.', uniqueStays: 'Every row needs its own value here.',
  custom: 'Custom', noPaging: 'first rows only', usualSize: 'Rows per page in new tables',

  reasons: {
    multi_table: 'It changes more than one table.',
    not_innodb: "This table's engine does not support safe undo.",
    no_primary_key: 'This table has no primary key, so rows cannot be matched.',
    is_view: 'This is a view, not a table.',
    has_trigger: 'A trigger on this table may change other data.',
    changes_key: 'It changes a column that identifies rows or that other tables point to.',
    cascade: 'It also changes rows in other tables, and those would not come back.',
    foreign_key: 'This table is linked to other tables.',
    limit_without_order: 'LIMIT has no exact order, so the affected rows are not certain.',
    unstable_where: 'The condition can give a different result each time.',
    no_side_database: 'WhoopSQL cannot create its backup database on this server.',
    sql_mode: "This server's SQL mode prevents a reliable reading of the command.",
    unsupported: 'This kind of command has no backup.',
    turned_off: 'Undo was turned off for this change.',
    subquery: 'The condition contains another query.',
    unknown_function: 'It uses a function whose result may change.',
    ignore: 'IGNORE hides errors, so the result is not certain.',
    aborted: 'It was interrupted before anything changed.',
    no_privilege: 'Your database user lacks a permission that undo needs.',
  } as Record<string, string>,
  unknownReason: (key: string) => `The server gave this reason: ${key}.`,

  errors: {
    invalid_where: 'This WHERE could not be read. Write one condition, without a semicolon.',
    invalid_filter: 'This filter value does not fit its operator.',
    invalid_cursor: 'This page is no longer valid. Go to the first page.',
    unrecorded: 'It was saved, but it could not be written to the history.',
    invalid_binary: 'Binary values are written as pairs of hex digits, such as 0a ff.',
    too_many_rows: 'At most 1,000 changes can be saved at once.',
    generated_column: 'The database calculates this column, so it cannot be written.',
    network: 'WhoopSQL is not responding. Check that the program is still running.',
    db_error: 'The connection to the database server failed.',
    invalid_password: 'The password is wrong.',
    too_many_attempts: 'Too many wrong passwords. Try again in a minute.',
    tls_unavailable: 'This server does not offer encryption. Turn on TLS there. If you trust the network, choose Use if available.',
    tls_failed: 'An encrypted connection to the server could not be made. Its TLS version or certificate may be too old. If you trust the network, choose Off.',
    tls_locked: 'Whoever installed WhoopSQL set the encryption, and it cannot be made looser here.',
    tls_untrusted: 'The certificate of this server could not be trusted. Check the host name, or give WhoopSQL the right CA file.',
    host_locked: 'WhoopSQL is set up to connect only to its own server.',
    too_many_sessions: 'Too many people are signed in. Try again later.',
    unauthorized: 'Open WhoopSQL with the address it printed when it started.',
    not_connected: 'The session has ended. Connect again.',
    plan_not_found: 'This check is too old. Run the query again.',
    statement_not_found: 'This check is too old. Run the query again.',
    protected_database: 'WhoopSQL keeps its backups and history in _whoopsql, so commands cannot change it.',
    read_only: 'This database user can only read.',
    table_not_found: 'This table no longer exists.',
    table_exists: 'A table with this name exists again. Nothing was changed.',
    not_undoable: 'This can no longer be undone. Nothing was changed.',
    change_not_found: 'This change is no longer in the history.',
    undo_unavailable: 'The table changed after it was checked, so this can no longer be undone. Nothing was changed. Run it again for a new check.',
    undo_mismatch: 'The backup did not match the affected rows, so everything was rolled back. Nothing was changed.',
    confirmation_required: 'This needs your confirmation first. Nothing was changed. Run it again.',
    session_command: 'Each command runs on its own here, so BEGIN, COMMIT, SET, USE, LOCK TABLES and temporary tables have no effect.',
    cancelled: 'Stopped.',
    plan_used: 'This check was already used. Run the query again.',
    triggers_added: 'A trigger was added to this table after the change. Undoing would run it, and it may change other data. Nothing was changed yet.',
    already_undone: 'This was already undone.',
    not_empty: 'The table has new rows. Undoing would replace them, so nothing was changed.',
    undo_unique_conflict: 'Another row now uses the same unique value. Nothing was changed.',
    undo_fk_conflict: 'A linked row in another table is gone. Nothing was changed.',
    schema_changed: "The table's columns have changed since then. Nothing was changed.",
  } as Record<string, string>,
  unknownError: (code: string) => `Unexpected error: ${code}.`,
  sqlError: (message: string, code?: number, line?: number) =>
    `${message}${code ? ` (MySQL ${code}${line ? `, line ${line}` : ''})` : ''}`,
};

const tr: typeof en = {
  locale: 'tr',
  num: (n) => trNum.format(n),
  rows: rowsTr,
  aboutRows: (n) => `~${rowsTr(n)}`,

  host: 'Sunucu', port: 'Port', user: 'Kullanıcı', password: 'Parola', database: 'Veritabanı', optional: 'İsteğe bağlı',
  connect: 'Bağlan', connecting: 'Bağlanıyor…', connected: 'Bağlandı', signedIn: 'Giriş yapıldı', disconnect: 'Bağlantıyı kes', signIn: 'Giriş yap', signingIn: 'Giriş yapılıyor…', signOut: 'Çıkış yap',
  signInNote: "Veritabanının değil, bu WhoopSQL'in parolası.", hostLocked: "WhoopSQL'i kuran kişi yalnız bu sunucuya izin vermiş.",
  encryption: 'Şifreleme',
  tls: { off: 'Kapalı', preferred: 'Varsa kullan', required: 'Zorunlu', verify: 'Zorunlu ve sertifikayı doğrula' },
  tlsShort: { off: 'Kapalı', preferred: 'Varsa kullan', required: 'Zorunlu', verify: 'Doğrulamalı' },
  tlsFixed: "WhoopSQL'i kuran kişi belirledi",
  tlsUnavailableFixed: 'Bu sunucu şifreleme sunmuyor, bu WhoopSQL ise zorunlu tutuyor. Sunucuda TLS açılmalı.',
  tlsFailed: 'Sunucuyla şifreli bağlantı kurulamadı. Sunucunun TLS sürümü ya da sertifikası çok eski olabilir.',
  encrypted: 'Bağlantı şifreli', notEncrypted: 'Bağlantı şifreli değil', notEncryptedShort: 'şifresiz',
  passwordNote: 'Parola bellekte durur, hiçbir yere kaydedilmez.',

  tables: 'Tablolar', language: 'Dil', theme: 'Tema',
  themeAuto: 'Sistem', themeLight: 'Açık', themeDark: 'Koyu',
  noTables: 'Bu veritabanında tablo yok.',
  retry: 'Yeniden dene', close: 'Kapat',
  rowsTab: 'Satırlar', structureTab: 'Yapı', openInQuery: 'Sorguda aç',
  emptyTable: 'Bu tablo boş.',
  notPageable: (n) => `Sayfalamak için birincil anahtar yok. İlk ${rowsTr(n)} gösteriliyor.`,
  colName: 'Sütun', colType: 'Tür', colNull: 'NULL olabilir', colDefault: 'Varsayılan', colExtra: 'Ek',
  yes: 'Evet', no: 'Hayır', indexes: 'İndeksler', unique: 'benzersiz',
  cellCut: (bytes) => `Bu, değerin yalnız başı. Tamamı ${trNum.format(bytes)} bayt.`,
  binary: (bytes) => `İkili değer, ${trNum.format(bytes)} bayt, onaltılık gösteriliyor.`,

  run: 'Çalıştır', stop: 'Durdur', stopping: 'Durduruluyor…', checking: 'Denetleniyor…', running: 'Çalışıyor…', ran: 'Çalıştı',
  editorLabel: 'SQL editörü', editorHint: "SQL'i buraya yazın",
  results: 'Sonuçlar', noRows: 'Eşleşen satır yok.',
  took: (rows, ms) => `${rowsTr(rows)}, ${trNum.format(ms)} ms`,
  truncated: 'Daha fazla satır var. Yalnız ilk 500 satır gösteriliyor.',
  notRun: 'Çalışmadı', failed: 'Başarısız', failedUnknown: 'Sonuç bilinmiyor', done: 'Tamam',
  waiting: 'Yanıtınız bekleniyor',
  undoRefused: 'Geri alınamadı. Veritabanı sunucusu işlemi kabul etmedi.',
  undoLocked: 'Geri alınamadı. Bu satırları şu anda başka biri kullanıyor. Biraz sonra yeniden deneyin.',
  undoDenied: 'Geri alınamadı. Veritabanı kullanıcınızın gereken yetkisi yok.',
  undoBroken: 'Geri alınamadı. WhoopSQL beklenmeyen bir sorunla karşılaştı.',
  leftFilter: 'Bu satır artık süzgece uymuyor.', leftPage: 'Bu satır artık bu sayfada değil.',
  outcomeUnknown: 'Komut çalışırken bağlantı koptu, tamamlanıp tamamlanmadığı bilinmiyor. Yeniden çalıştırmadan önce veriyi kontrol edin.',

  ask: (kind, table, rows, exact) => {
    const n = rows === undefined ? 'satırlar' : exact ? rowsTr(rows) : `yaklaşık ${rowsTr(rows)}`;
    if (kind === 'delete') return `${table} tablosundan ${n} silinsin mi?`;
    if (kind === 'update') return `${table} tablosunda ${n} güncellensin mi?`;
    if (kind === 'drop_table') return `${table} tablosu kaldırılsın mı?`;
    if (kind === 'truncate') return `${table} tablosu boşaltılsın mı?`;
    return 'Bu komut çalıştırılsın mı?';
  },
  act: (kind, _table, rows, exact) => {
    const n = rows === undefined || !exact ? 'Satırları' : `${rowsTr(rows)}ı`;
    if (kind === 'delete') return `${n} sil`;
    if (kind === 'update') return `${n} güncelle`;
    if (kind === 'drop_table') return 'Tabloyu kaldır';
    if (kind === 'truncate') return 'Tabloyu boşalt';
    return 'Komutu çalıştır';
  },
  permanently: (action) => `${action}, geri dönüşü yok`,
  cancel: 'Vazgeç',
  canUndo: 'Bunu sonradan geri alabilirsiniz.',
  warnings: {
    triggers_unverified: 'Veritabanı kullanıcınız bu tabloda tetikleyici olup olmadığını göremiyor. Varsa başka veriyi de değiştirebilir, geri almak onları geri getirmez.',
    foreign_keys_unverified: 'Veritabanı kullanıcınız başka tabloların bu tabloya bağlı olup olmadığını göremiyor. Bağlıysa oradaki satırlar da değişebilir, geri almak onları geri getirmez.',
    other_databases_hidden: 'Başka veritabanlarındaki bağlı tablolar bu hesapla görülemiyor.',
  },
  planUsed: 'Bu komut bir kez gönderilmiş, çalışmış olabilir. Şimdi yeniden denetlendi. İkinci kez çalıştırmadan önce veriye bakın.',
  databasesHidden: 'Gizli veritabanları olabilir',
  undoAnyway: 'Yine de geri al', oldValues: 'Değişmeden önce', noOldValues: 'Satırlar yeni eklendi, eski hâlleri yok.', more: 'Devamını göster',
  cannotUndo: 'Bu işlem geri alınamaz.',
  noWhere: (table) => `WHERE yok. ${table} tablosundaki bütün satırlar etkilenir.`,
  noneMatch: 'Şu anda eşleşen satır yok.',
  large: 'Bu büyük bir değişiklik. Yedek için ek disk alanı ve süre gerekir.',
  keepBackup: 'Geri alabilmem için yedek tut',

  did: (kind, table, rows, sql) => {
    const n = rows == null ? 'satırlar' : rowsTr(rows);
    if (kind === 'edit') kind = editKind(sql);
    if (kind === 'insert') return `${table} tablosuna ${n} eklendi`;
    if (kind === 'delete') return `${table} tablosundan ${n} silindi`;
    if (kind === 'update') return `${table} tablosunda ${n} güncellendi`;
    if (kind === 'edit') return `${table} tablosunda ${n} değişti`;
    if (kind === 'drop_table') return `${table} tablosu kaldırıldı`;
    if (kind === 'truncate') return `${table} tablosu boşaltıldı`;
    if (kind === 'undo') return rows ? `${table} tablosunda ${n} eski hâline döndürüldü` : `${table} tablosu geri getirildi`;
    if (kind === 'orphan') return `${table} tablosundan kalmış bir yedek bulundu`;
    return `Çalıştırıldı: ${short(sql)}`;
  },
  at: (what, time) => `${what}, ${time}.`,
  lastChange: 'Son değişiklik',
  undoOff: 'Bu sunucuda geri alma kapalı.',
  changesFailed: 'Son değişiklik yüklenemedi.',
  undo: 'Geri al', undoing: 'Geri alınıyor…', undoneNow: 'Geri alındı',
  until: (time) => `Geri alma için son zaman: ${time}.`,
  expired: 'Yedeğinin süresi doldu, artık geri alınamaz.',
  undone: (kind, table, rows) =>
    kind === 'drop_table' || kind === 'truncate' ? `${table} tablosu geri getirildi`
      : `${rows == null ? 'Satırlar' : rowsTr(rows)} eski hâline döndü`,
  partial: (table, restored, left) =>
    `Kısmen geri alındı. ${table} tablosunda ${rowsTr(restored)} eski hâline döndü. Sonradan değişen ${rowsTr(left)} olduğu gibi bırakıldı.`,
  conflict: (n) => `Hiçbir şey değişmedi. ${rowsTr(n)} o zamandan beri değişmiş, geri almak bunların üzerine yazardı.`,
  undoOthers: (n) => `Kalan ${rowsTr(n)}ı geri al`,
  showConflicts: 'Göster', hideConflicts: 'Gizle',
  conflictKeys: 'Değişen satırların birincil anahtarları',
  firstKeys: (shown, all) => `${trNum.format(all)} satırın ilk ${trNum.format(shown)} tanesi`,

  listWidth: 'Tablo listesinin genişliği', editorSize: 'Editörün yüksekliği',
  views: 'Görünümler', newQuery: 'Yeni sorgu', queryTab: (n) => `Sorgu ${n}`, closeTab: (name) => `${name} sekmesini kapat`, openTabs: 'Açık sekmeler',
  history: 'Geçmiş', noHistory: 'Henüz değişiklik yok. WhoopSQL ile yapılan her değişiklik burada kaydedilir.', historyOff: 'Bu sunucuda değişiklikler kaydedilmiyor.',
  pickChange: 'Okumak için bir değişiklik seçin.', time: 'Zaman', actor: 'Değiştiren', showOriginal: 'Geri alınan değişikliği göster',
  undoableUntil: (time) => `Son geri alma: ${time}`, undoableNow: 'Geri alınabilir',
  partlyUndone: (left) => `Kısmen geri alındı, ${rowsTr(left)} kaldı`, undoneBy: (who) => `Geri alan: ${who}`,
  undoneAt: (who, time) => `Geri alındı. Geri alan: ${who}, ${time}.`,
  backupExpired: 'Yedeğin süresi doldu', backupDeleted: 'Yedek silindi', deletedLong: 'Yedeği silindi, artık geri alınamaz.',
  notUndoable: 'Geri alınamaz', pendingShort: 'Tamamlanmadı',
  pending: 'Hâlâ çalışıyor ya da yarıda kesildi. Beş dakika sonra yeniden bağlanın, sonucu yedeğe bakılarak belirlenir.',
  orphan: 'Kaydı olmayan bir yedek bulundu. Program büyük olasılıkla işlemin ortasında kapandı. Yedek _whoopsql içinde durur, kendiliğinden silinmez.',
  tryRest: 'Kalanı yeniden dene', notYours: (who) => `Bu değişikliği ${who} başka bir oturumda yaptı.`, undoTheirs: (who) => `Geri al, yapan: ${who}`,
  deleteBackup: 'Yedeği sil', deleteBackupAsk: 'Bundan sonra bu değişiklik bir daha geri alınamaz. Kaydı geçmişte kalır.',
  unrecorded: 'Komut çalıştı ama geçmişe yazılamadı.',
  badLogin: 'Kullanıcı adı ya da parola yanlış.', noServer: 'Bu adreste yanıt veren bir veritabanı sunucusu yok.',
  start: 'Soldan bir tablo seçin ya da adıyla bulun.', showAll: 'Tamamını göster', showLess: 'Kısalt', details: 'Ayrıntı', pickRow: 'Okumak için bir satır seçin.',
  key: 'anahtar', sample: (n, all) => (n === 1 && all ? 'Değişecek satırın şimdiki hâli' : `Değişecek ${all ? '' : 'ilk '}${n} satırın şimdiki hâli`),
  saved: 'Kayıtlı bağlantılar', forget: 'Kaldır',
  keys: 'Klavye',
  keyWords: {
    run: 'Sorguyu çalıştır', find: 'Tablo ya da komut bul', search: 'Tabloda ara', filter: 'Süzgeci aç ya da kapat', refresh: 'Yenile', copy: 'Hücreyi kopyala', switch: 'Açık sekmeye git', fresh: 'Yeni sorgu', past: 'Geçmiş', details: 'Satır panelini aç ya da kapat', list: 'Tablo listesini aç ya da kapat', stepBack: 'Kaydedilmemiş son değişikliği geri al',
    undo: 'Geri al tuşuna git, sonra Enter', arrows: 'Oklar', space: 'Boşluk', move: 'Tabloda gezin', open: 'Düzenle ya da değerin tamamını göster', save: 'Değişiklikleri kaydet', remove: 'Seçili satırları sil', leave: 'Vazgeç ya da editörden çık',
  },
  singleKeys: 'Tek tuşlu kısayolları kullan',

  databases: 'Veritabanları', commands: 'Komutlar', settings: 'Ayarlar', lightTheme: 'Açık tema', darkTheme: 'Koyu tema',
  find: 'Tablo ya da komut bul', findHint: 'Tablo ya da komut', nothingFound: (text) => `“${text}” için sonuç yok.`, startTitle: 'Açık bir şey yok',
  findIn: (table) => `${table} içinde ara`, filter: 'Süzgeç', filtered: 'süzülmüş', clearFilter: 'Süzgeci temizle', match: 'Eşleşme', and: 've', or: 'veya',
  operator: 'İşleç', value: 'Değer', addCond: 'Koşul ekle', removeCond: 'Koşulu sil', whereHint: "total > 100 AND status = 'iade'", rawSql: 'Ham SQL', anyColumn: 'Herhangi bir sütun', searchColumn: 'Sütun bul', useCond: 'Bu koşulu kullan', applied: 'Uygulandı', notApplied: 'Değişti, henüz uygulanmadı', applyAll: 'Tümünü uygula', clear: 'Temizle', listHint: 'a, b, c',
  ops: { eq: 'eşittir', neq: 'eşit değil', gt: 'büyüktür', gte: 'en az', lt: 'küçüktür', lte: 'en çok', contains: 'içerir', starts_with: 'ile başlar', ends_with: 'ile biter', in: 'listede', between: 'arasında', is_null: 'boş (NULL)', not_null: 'boş değil' },
  columns: 'Sütunlar', sortAsc: 'Artan sırala', sortDesc: 'Azalan sırala', moveLeft: 'Sola taşı', moveRight: 'Sağa taşı', hide: 'Sütunu gizle',
  count: 'Say', counting: 'Sayılıyor…', page: (n) => `Sayfa ${n}`, prevPage: 'Önceki sayfa', nextPage: 'Sonraki sayfa', firstPage: 'İlk sayfa', lastPage: 'Son sayfa',
  goToPage: 'Sayfaya git', go: 'Git', countRows: 'Kesin say', pageSize: 'Sayfadaki satır', fromEnd: (n) => (n === 1 ? 'Son' : `Son − ${trNum.format(n - 1)}`),
  noRowsText: 'Süzgece uyan satır kalmadı.', notLoaded: 'Satırlar yüklenemedi',
  export: 'Dışa aktar', exporting: 'Aktarılıyor…', exported: 'Aktarıldı', exportTable: (table) => `Dışa aktar: ${table}`, allMatching: 'Süzgeçten geçen tümü', selectedRows: (n) => `Seçili ${rowsTr(n)}`,
  escapeFormulas: 'Formüle benzeyen metni tablolama programları için güvenli yap', copy: 'Kopyala', copying: 'Kopyalanıyor…', copied: 'Kopyalandı', copyCell: 'Değeri kopyala', copyRow: 'Satırı kopyala', copyRows: (n) => `${rowsTr(n)} kopyala`,
  filterBy: 'Bu değere göre süz', follow: 'Bağlı satıra git', goToRow: (table) => `Git: ${table}`, rowsPointing: (table) => `${table} içindeki bağlı satırlar`,
  pointsTo: 'Baktığı tablolar', pointedBy: 'Buna bakan tablolar', deleting: 'Siliniyor…',
  untilDays: (iso) => `${daysLeft(iso)} gün içinde geri alınabilir`,

  edit: 'Düzenle', setNull: 'NULL yap', setEmpty: 'Boş metin yap', apply: 'Uygula', byDefault: 'oto', wasValue: (v) => `Şimdiki değer: ${v}`,
  addRow: 'Satır ekle', duplicate: 'Satırı çoğalt', duplicateRows: (n) => `${rowsTr(n)} çoğalt`, deleteRow: 'Satırı sil', deleteRows: (n) => `${rowsTr(n)} sil`,
  revertCell: 'Bu hücreden vazgeç', revertRow: 'Satırdaki değişiklikten vazgeç', revertRows: (n) => `${rowsTr(n)}daki değişiklikten vazgeç`,
  notSaved: 'kaydedilmedi', discard: 'Değişiklikleri at', discardSignOut: 'At ve çık', discardDisconnect: 'At ve bağlantıyı kes', discardAsk: (n) => `${changesTr(n)} atılsın mı?`, discardText: 'Kaydedilmediler, geri getirilemezler.',
  save: 'Kaydet', saving: 'Kaydediliyor…', savedWord: 'Kaydedildi', saveCount: (n) => `${changesTr(n)} kaydet`, willSave: (n) => `${changesTr(n)} yazılacak`,
  savesTogether: 'Tek işlemde yazılır, sonradan geri alınabilir.',
  saveConflict: (n) => `Hiçbir şey kaydedilmedi. Bu arada ${rowsTr(n)} değişmiş`, saveConflictText: 'Siz okuduktan sonra bu satırları başkası değiştirmiş.',
  wasRead: 'Okuduğunuz', isNow: 'Şimdiki', yours: 'Sizinki', unchanged: 'değişmedi', rowGone: 'Bu satır silinmiş.', dropMine: 'Benimkinden vazgeç', keepMine: 'Benimki kalsın, yeniden kaydet',
  pastOf: (table) => `${table} tablosunun geçmişi`, wholeHistory: 'Bütün geçmiş', noPast: 'Bu tabloda kayıtlı değişiklik yok.', now: 'Şimdi', show: 'Göster',

  mixed: 'Farklı değerler', emptyText: 'boş metin', setDefault: 'Varsayılan yap', toOriginal: 'Özgün değere dön', badJson: 'Bu geçerli bir JSON değil.', moreFor: (name) => `${name} için seçenekler`, moreActions: 'Diğer',
  findField: 'Alan bul', noField: 'Bu adda alan yok.', pickToEdit: 'Düzenlemek için bir satır seçin.', panelWidth: 'Satır panelinin genişliği', writesTo: (n) => `Yazdığınız değer seçili ${rowsTr(n)}ın hepsine gider.`,
  willBeDeleted: 'Bu satır silinmek üzere.', keyStays: 'Satırı bu değer tanımlıyor, değiştirilemez.', uniqueStays: 'Burada her satırın kendi değeri olmalı.',
  custom: 'Özel', noPaging: 'yalnız ilk satırlar', usualSize: 'Yeni tablolarda sayfadaki satır',

  reasons: {
    multi_table: 'Birden çok tabloyu değiştiriyor.',
    not_innodb: 'Tablonun motoru güvenli geri almayı desteklemiyor.',
    no_primary_key: 'Tabloda birincil anahtar yok, satırlar eşleştirilemez.',
    is_view: 'Bu bir tablo değil, görünüm.',
    has_trigger: 'Tablodaki bir tetikleyici başka veriyi değiştirebilir.',
    changes_key: 'Satırı tanımlayan ya da başka tabloların baktığı bir sütunu değiştiriyor.',
    cascade: 'Başka tablolardaki satırları da değiştirir, onlar geri gelmez.',
    foreign_key: 'Bu tablo başka tablolara bağlı.',
    limit_without_order: 'LIMIT kesin bir sıraya bağlı değil, hangi satırların etkileneceği belli değil.',
    unstable_where: 'Koşul her çalıştığında farklı sonuç verebilir.',
    no_side_database: 'WhoopSQL bu sunucuda yedek veritabanını açamıyor.',
    sql_mode: 'Sunucunun SQL modu komutun güvenle okunmasını engelliyor.',
    unsupported: 'Bu tür komutun yedeği alınmıyor.',
    turned_off: 'Bu işlem için geri alma kapatıldı.',
    subquery: 'Koşulun içinde başka bir sorgu var.',
    unknown_function: 'Sonucu değişebilen bir fonksiyon kullanıyor.',
    ignore: 'IGNORE hataları gizler, sonuç kesin bilinemez.',
    aborted: 'Hiçbir şey değişmeden yarıda kesildi.',
    no_privilege: 'Veritabanı kullanıcınızın geri alma için gereken bir yetkisi yok.',
  },
  unknownReason: (key) => `Sunucunun bildirdiği sebep: ${key}.`,

  errors: {
    invalid_where: 'Bu WHERE okunamadı. Noktalı virgül olmadan tek bir koşul yazın.',
    invalid_filter: 'Süzgeç değeri işlecine uymuyor.',
    invalid_cursor: 'Bu sayfa artık geçerli değil. İlk sayfaya gidin.',
    unrecorded: 'Kaydedildi ama geçmişe yazılamadı.',
    invalid_binary: 'İkili değer onaltılık basamak çiftleriyle yazılır, örneğin 0a ff.',
    too_many_rows: 'Bir kerede en çok 1.000 değişiklik kaydedilebilir.',
    generated_column: 'Bu sütunu veritabanı hesaplar, yazılamaz.',
    network: 'WhoopSQL yanıt vermiyor. Programın hâlâ çalıştığını kontrol edin.',
    db_error: 'Veritabanı sunucusuyla bağlantı kurulamadı.',
    invalid_password: 'Parola yanlış.',
    too_many_attempts: 'Çok fazla yanlış parola girildi. Bir dakika sonra yeniden deneyin.',
    tls_unavailable: 'Bu sunucu şifreleme sunmuyor. Sunucuda TLS açın. Ağa güveniyorsanız Varsa kullan seçin.',
    tls_failed: 'Sunucuyla şifreli bağlantı kurulamadı. Sunucunun TLS sürümü ya da sertifikası çok eski olabilir. Ağa güveniyorsanız Kapalı seçin.',
    tls_locked: "Şifreleme ayarını WhoopSQL'i kuran kişi belirlemiş, burada gevşetilemez.",
    tls_untrusted: "Sunucunun sertifikasına güvenilemedi. Sunucu adını denetleyin ya da WhoopSQL'e doğru CA dosyasını verin.",
    host_locked: 'WhoopSQL yalnız kendi sunucusuna bağlanacak şekilde kurulmuş.',
    too_many_sessions: 'Çok fazla oturum açık. Daha sonra yeniden deneyin.',
    unauthorized: "WhoopSQL'i açılışta yazdığı adresle açın.",
    not_connected: 'Oturum sona erdi. Yeniden bağlanın.',
    plan_not_found: 'Bu denetimin süresi doldu. Sorguyu yeniden çalıştırın.',
    statement_not_found: 'Bu denetimin süresi doldu. Sorguyu yeniden çalıştırın.',
    protected_database: 'WhoopSQL yedekleri ve geçmişi _whoopsql içinde tutar, komutlar onu değiştiremez.',
    read_only: 'Bu veritabanı kullanıcısı yalnız okuyabilir.',
    table_not_found: 'Bu tablo artık yok.',
    table_exists: 'Aynı adda bir tablo yeniden oluşmuş. Hiçbir şey değişmedi.',
    not_undoable: 'Bu artık geri alınamaz. Hiçbir şey değişmedi.',
    change_not_found: 'Bu değişiklik geçmişte artık yok.',
    undo_unavailable: 'Tablo denetimden sonra değişti, bu işlem artık geri alınamaz. Hiçbir şey değişmedi. Yeni denetim için yeniden çalıştırın.',
    undo_mismatch: 'Yedek etkilenen satırlarla uyuşmadı, işlem bütünüyle iptal edildi. Hiçbir şey değişmedi.',
    confirmation_required: 'Önce onayınız gerekiyor. Hiçbir şey değişmedi. Yeniden çalıştırın.',
    session_command: 'Burada her komut tek başına çalışır, bu yüzden BEGIN, COMMIT, SET, USE, LOCK TABLES ve geçici tablolar etkisizdir.',
    cancelled: 'Durduruldu.',
    plan_used: 'Bu denetim zaten kullanıldı. Sorguyu yeniden çalıştırın.',
    triggers_added: 'Bu değişiklikten sonra tabloya tetikleyici eklenmiş. Geri almak onu da çalıştırır, başka veri değişebilir. Henüz hiçbir şey değişmedi.',
    already_undone: 'Bu işlem zaten geri alınmış.',
    not_empty: 'Tabloda yeni satırlar var. Geri almak onların yerine geçerdi, hiçbir şey değişmedi.',
    undo_unique_conflict: 'Aynı benzersiz değeri şimdi başka bir satır kullanıyor. Hiçbir şey değişmedi.',
    undo_fk_conflict: 'Başka tablodaki bağlı satır artık yok. Hiçbir şey değişmedi.',
    schema_changed: 'Tablonun sütunları o zamandan beri değişmiş. Hiçbir şey değişmedi.',
  },
  unknownError: (code) => `Beklenmeyen hata: ${code}.`,
  sqlError: (message, code, line) => `${message}${code ? ` (MySQL ${code}${line ? `, satır ${line}` : ''})` : ''}`,
};

export type Text = typeof en;
export const texts: Record<Lang, Text> = { en, tr };
export const TextContext = createContext<Text>(en);
export const useText = () => useContext(TextContext);

export const keyRows = ({ keyWords: k }: Text) => [
  [runKey, k.run], [findKey, k.find], ['/', k.search], [`F, ${mod('F')}`, k.filter], [mod('S'), k.save], [mod('R'), k.refresh], [mod('C'), k.copy], [`${detailsKey}, ${k.space}`, k.details], ['L', k.list], [mod('Z'), k.stepBack], ['1 – 9', k.switch], ['N', k.fresh], ['H', k.past], ['U', k.undo],
  [k.arrows, k.move], ['Enter', k.open], [mac ? '⌫' : 'Del', k.remove], ['Esc', k.leave],
];

export const reasonText = (t: Text, key: string | null | undefined) =>
  key ? t.reasons[key] ?? t.unknownReason(key) : '';

/** Keeps password managers out of fields that hold data. */
export const noFill = { autoComplete: 'off', 'data-1p-ignore': 'true', 'data-lpignore': 'true', 'data-bwignore': 'true' } as const;

/** Changes from the table are stored as one kind. Their SQL tells more, because it is always written as deletes, updates, inserts. */
function editKind(sql: string) {
  if (sql.startsWith('INSERT INTO ')) return 'insert';
  return sql.split('\n').every((x) => x.startsWith('DELETE FROM ')) ? 'delete' : 'edit';
}

export function errorText(t: Text, e: ApiError) {
  if (e.mysqlCode === 1317) return t.errors.cancelled;
  if (e.code === 'sql') return t.sqlError(e.message, e.mysqlCode, e.line);
  return t.errors[e.code] ?? t.reasons[e.code] ?? `${t.unknownError(e.code)} ${e.message}`.trim();
}

export const fullTime = (t: Text, iso: string) =>
  new Intl.DateTimeFormat(t.locale, { dateStyle: 'long', timeStyle: 'medium', hourCycle: 'h23' }).format(new Date(iso));

export function dayText(t: Text, iso: string) {
  const midnight = (d: Date) => new Date(d.getFullYear(), d.getMonth(), d.getDate()).getTime();
  const ago = Math.round((midnight(new Date(iso)) - midnight(new Date())) / 864e5);
  if (ago < -1) return new Intl.DateTimeFormat(t.locale, { dateStyle: 'full' }).format(new Date(iso));
  const word = new Intl.RelativeTimeFormat(t.locale, { numeric: 'auto' }).format(ago, 'day');
  return word[0].toLocaleUpperCase(t.locale) + word.slice(1);
}

export function timeText(t: Text, iso: string, clockOnly = false) {
  const d = new Date(iso);
  const today = clockOnly || d.toDateString() === new Date().toDateString();
  return new Intl.DateTimeFormat(t.locale, today
    ? { hour: '2-digit', minute: '2-digit', hourCycle: 'h23' }
    : { day: 'numeric', month: 'short', hour: '2-digit', minute: '2-digit', hourCycle: 'h23' }).format(d);
}
