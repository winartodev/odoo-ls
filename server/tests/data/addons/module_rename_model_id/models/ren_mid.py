from odoo import fields, models


class RenMid(models.Model):
    _name = 'ren.mid'
    _description = 'Rename model id'

    title = fields.Char()

    def use(self):
        return self.env.ref('module_rename_model_id.model_ren_mid')
