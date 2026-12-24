// The sample server reads this once while it loads, so it has to be imported before it.
const user = 'demo@localhost';
sessionStorage.setItem('mock-user', user);
// Data starts over with every load, so tabs and unsaved edits from the last one must not come back.
sessionStorage.setItem('work', JSON.stringify({ who: `${user} MariaDB`, db: 'shop', active: 1, tabs: [{ id: 1, db: 'shop', table: 'orders', loose: false }] }));
