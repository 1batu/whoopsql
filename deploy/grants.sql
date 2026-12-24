-- Database accounts for WhoopSQL, so nobody has to log in as root.
-- The install guide shows the command that fills in __DATABASE__, __HOST__ and __PASSWORD__.
-- In a GRANT, _ in a database name matches any character. Write my\_app for my_app.

-- 1. One database, with full undo
CREATE USER 'whoopsql'@'__HOST__' IDENTIFIED BY '__PASSWORD__';
GRANT SELECT, INSERT, UPDATE, DELETE, CREATE, DROP, ALTER, INDEX, REFERENCES, TRIGGER, SHOW VIEW
  ON `__DATABASE__`.* TO 'whoopsql'@'__HOST__';
-- Undo keeps old rows here. An account with this grant can read the old rows of every
-- database changed through WhoopSQL, so give it only to people who may see them all.
GRANT SELECT, INSERT, UPDATE, DELETE, CREATE, DROP, ALTER, INDEX
  ON `\_whoopsql`.* TO 'whoopsql'@'__HOST__';

-- 2. More databases for the same account: one line for each
-- GRANT SELECT, INSERT, UPDATE, DELETE, CREATE, DROP, ALTER, INDEX, REFERENCES, TRIGGER, SHOW VIEW
--   ON `second\_database`.* TO 'whoopsql'@'__HOST__';

-- 3. Read only: can look and export, cannot change anything
-- CREATE USER 'whoopsql_read'@'__HOST__' IDENTIFIED BY '__READ_PASSWORD__';
-- GRANT SELECT, SHOW VIEW ON `__DATABASE__`.* TO 'whoopsql_read'@'__HOST__';
