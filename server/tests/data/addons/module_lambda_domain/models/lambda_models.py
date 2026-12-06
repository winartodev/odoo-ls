from odoo import models, fields


class LambdaBom(models.Model):
    _name = 'lambda.bom'

    state = fields.Selection([('prelim', 'Preliminary'), ('done', 'Done')])
    revision_count = fields.Integer()


class LambdaSection(models.Model):
    _name = 'lambda.section'

    name = fields.Char()
    bom_id = fields.Many2one('lambda.bom')
    parent_id = fields.Many2one('lambda.section')

    def locked(self):
        return self.filtered(lambda s: s.bom_id.state != 'prelim')

    def mapped_names(self):
        return self.mapped(lambda m: m.name)

    def ordered(self):
        return self.sorted(key=lambda o: o.bom_id)

    def grouped_by_bom(self):
        return self.grouped(lambda g: g.bom_id)

    def chained(self):
        return self.filtered(lambda c: c.bom_id).filtered(lambda d: d.name)

    def builtin_sorted(self):
        items = [(1, 'b'), (2, 'a')]
        return sorted(items, key=lambda x: x[1])
