'use strict';

module.exports = {
  async up(queryInterface) {
    await queryInterface.sequelize.query(`
      ALTER TABLE activity_event_recipients
      ADD COLUMN notification_kind VARCHAR(16),
      ADD COLUMN history_visible BOOLEAN NOT NULL DEFAULT true
    `);
  },

  async down(queryInterface) {
    await queryInterface.sequelize.query(`
      ALTER TABLE activity_event_recipients
      DROP COLUMN notification_kind, DROP COLUMN history_visible
    `);
  }
};
